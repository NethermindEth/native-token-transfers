import {
  Contract,
  StrKey,
  nativeToScVal,
  rpc as SorobanRpc,
} from "@stellar/stellar-sdk";
import { encoding, toChainId } from "@wormhole-foundation/sdk-base";
import type { Network } from "@wormhole-foundation/sdk-base";
import type {
  AccountAddress,
  ChainAddress,
  ChainsConfig,
  Contracts,
} from "@wormhole-foundation/sdk-definitions";
import type {
  Ntt,
  NttWithExecutor,
} from "@wormhole-foundation/sdk-definitions-ntt";
import {
  StellarAddress,
  StellarPlatform,
  nativeSacId,
} from "@wormhole-foundation/sdk-stellar";
import type {
  StellarChains,
  StellarPlatformType,
  StellarUnsignedTransaction,
} from "@wormhole-foundation/sdk-stellar";
import { STELLAR_ADDRESSES } from "./constants.js";
import { StellarNtt } from "./ntt.js";
import type { AuthorizedCall } from "./ntt.js";
import {
  addressArg,
  asAddress,
  asBigint,
  asBoolean,
  asBytes,
  asNumber,
  bytesArg,
  chainIdArg,
  recipientArg,
  structArg,
} from "./scval-types.js";

/**
 * Bindings for the `ntt-with-executor` wrapper: one Soroban call that transfers
 * through an NTT manager and pays the Wormhole Executor to deliver the message.
 *
 * The wrapper exists because a Stellar transaction permits only one top-level
 * `InvokeHostFunction`, so a client cannot batch the manager transfer and
 * `request_execution` the way Sui's PTB or an EVM multicall can. Every move of
 * the sender's funds runs under the single auth tree rooted at the sender; the
 * executor's XLM fee passes through the wrapper, which pays the executor as
 * itself.
 *
 * The wrapper binds the executor contract at construction; the manager is a
 * per-call argument, which is why one wrapper serves every manager on the
 * chain.
 */
export class StellarNttWithExecutor<N extends Network, C extends StellarChains>
  implements NttWithExecutor<N, C>
{
  /**
   * `wrapperAddress` overrides {@link STELLAR_ADDRESSES}, which is how a
   * localnet or a private deployment names its own wrapper — the table carries
   * an entry only where a public deployment exists, and an invented address is
   * worse than none.
   */
  constructor(
    readonly network: N,
    readonly chain: C,
    readonly provider: SorobanRpc.Server,
    readonly contracts: Contracts & { ntt?: Ntt.Contracts },
    readonly wrapperAddress?: string
  ) {
    if (wrapperAddress !== undefined && !StrKey.isValidContract(wrapperAddress))
      throw new Error(`wrapperAddress for ${chain} is not a contract id`);
  }

  /**
   * Creates a binding for the chain the RPC endpoint serves.
   *
   * The wrapper address comes from {@link STELLAR_ADDRESSES}, because the chain
   * configuration carries no field for it. Throws if that config names a
   * different network than the endpoint reports.
   */
  static async fromRpc<N extends Network>(
    provider: SorobanRpc.Server,
    config: ChainsConfig<N, StellarPlatformType>
  ): Promise<StellarNttWithExecutor<N, StellarChains>> {
    const [network, chain] = await StellarPlatform.chainFromRpc(provider);
    const conf = config[chain]!;
    if (conf.network !== network)
      throw new Error(`Network mismatch: ${conf.network} !== ${network}`);
    return new StellarNttWithExecutor(
      network as N,
      chain,
      provider,
      conf.contracts
    );
  }

  /**
   * Transfers `amount` through `ntt` and pays the executor to relay it.
   *
   * `amount` is the **whole** amount, referrer fee included. The quote states
   * the fee as an absolute `transferTokenFee`, but the wrapper takes a rate: it
   * computes the fee on-chain as `dbps` (tenths of a basis point) of `amount`
   * and bridges the rest. The rate sent is the quoted fee over `amount`,
   * rounded down, so the referrer is paid at most `quote.transferTokenFee` and
   * the amount bridged is at least `quote.remainingAmount`; the shortfall is
   * under `amount / 100_000` plus the dust the wrapper trims to
   * `min(8, sourceDecimals, peerDecimals)` decimals. The wrapper has no
   * native-token referrer fee, so a quote with `nativeTokenFee` is refused.
   *
   * `sender` alone authorizes every token movement — the referrer fee, the
   * manager's lock or burn and transceiver fees, and the executor's XLM fee,
   * which it pays to the wrapper — and also sources the transaction, so the
   * envelope signature covers the whole auth tree and no auth entry needs a
   * separate signature. The wrapper, not the sender, pays the executor: a
   * request the sender signed would name the manager sequence, which a
   * transfer landing between simulation and submission makes stale.
   *
   * `wrapNative` has nothing to do here: XLM is already a SEP-41 contract on
   * Stellar, so the native token needs no wrapper. The contract also does not
   * expose `should_queue` — it forces `false`, because a rate-limited transfer
   * emits no message and paying a relayer to deliver nothing would be premature.
   */
  async *transfer(
    sender: AccountAddress<C>,
    destination: ChainAddress,
    amount: bigint,
    quote: NttWithExecutor.Quote,
    ntt: StellarNtt<N, C>,
    _wrapNative: boolean = false
  ): AsyncGenerator<StellarUnsignedTransaction<N, C>> {
    // This check names a stale quote as such, rather than letting it arrive as
    // `ExecutorError::QuoteExpired (11)` out of a simulation.
    if (new Date() >= quote.expires)
      throw new Error(`Quote expired at ${quote.expires.toISOString()}`);

    if (quote.nativeTokenFee !== 0n)
      throw new Error(
        `The ${this.chain} wrapper pays the referrer in the transfer token only; ` +
          `got a native token fee of ${quote.nativeTokenFee}`
      );
    if (quote.transferTokenFee < 0n || quote.transferTokenFee >= amount)
      throw new Error(
        `Transfer token fee ${quote.transferTokenFee} is not below the ${amount} sent`
      );
    if (quote.transferTokenFee + quote.remainingAmount !== amount)
      throw new Error(
        `The quote's fee ${quote.transferTokenFee} and remaining amount ` +
          `${quote.remainingAmount} do not add up to the ${amount} sent`
      );

    // The wrapper takes the fee as a rate, so the quote's absolute fee becomes
    // the largest `dbps` whose fee does not exceed it. `dbps` crosses the ABI
    // as a `u32` but has to fit the on-wire `u16` fee field, which is also what
    // keeps the `Number` conversion below in range.
    const referrerFeeDbps =
      (quote.transferTokenFee * DBPS_DENOMINATOR) / amount;
    if (referrerFeeDbps > MAX_U16)
      throw new Error(
        `Transfer token fee ${quote.transferTokenFee} of ${amount} is ` +
          `${referrerFeeDbps} dbps, which does not fit the u16 wire field`
      );

    // The wrapper pays the fee on Stellar in the transfer token, with a plain
    // `token.transfer`, so the referrer has to be an address this chain can
    // name. A Stellar `UniversalAddress` is the one-way `hash_address` and is no
    // help, so require the native form rather than trying to invert it.
    const { address: referrer } = quote.referrer;
    if (!StellarAddress.instanceof(referrer))
      throw new Error(
        `The referrer fee is paid on ${this.chain}, so quote.referrer must be a ` +
          `native Stellar address; got ${referrer.toString()} on ${quote.referrer.chain}`
      );

    // Everything that can be settled without the network is settled first, so
    // an unusable call fails on what is wrong with it rather than on an RPC.
    const wrapper = this.wrapper();
    const from = ntt.source(sender, "the sender");
    const recipient = recipientArg(destination);
    const payee = await this.payee(quote.payeeAddress);

    yield await ntt.prepare(
      from,
      new Contract(wrapper).call(
        "transfer",
        addressArg(from),
        addressArg(ntt.managerAddress),
        nativeToScVal(amount, { type: "i128" }),
        structArg({ chain: chainIdArg(destination.chain), recipient }),
        structArg({
          dbps: nativeToScVal(Number(referrerFeeDbps), { type: "u32" }),
          referrer: addressArg(referrer),
        }),
        structArg({
          amount: nativeToScVal(quote.estimatedCost, { type: "i128" }),
          payee: addressArg(payee),
          // The executor moves an exact `amount`, so nothing is left to refund
          // on this side; the field is recorded in the request event for the
          // relay provider, and the sender is who a refund is owed to. EVM
          // passes its sender here for the same reason.
          refund: addressArg(from),
          relay_instructions: bytesArg(quote.relayInstructions),
          signed_quote: bytesArg(quote.signedQuote),
        })
      ),
      "NttWithExecutor.transfer",
      "NttWithExecutor",
      // Below the wrapper, the sender authorizes the referrer fee, one manager
      // transfer, and the executor's XLM fee paid to the wrapper. The manager
      // transfer has to carry this call's sender, destination and
      // `should_queue` of false, and with the referrer fee it has to add up to
      // `amount`; its own moves then go to `transferPolicy`. The referrer fee
      // is bounded by the `dbps` of `amount` sent above, which the wrapper rounds
      // down, and the executor's XLM by the quoted cost.
      async (children) => {
        const native = nativeSacId(this.network);
        let transfer: AuthorizedCall | undefined;
        let referrerFee = 0n;
        let relayFee = 0n;
        for (const call of children) {
          if (
            call.contract === ntt.managerAddress &&
            call.method === "transfer"
          ) {
            if (transfer !== undefined)
              throw new Error("The auth tree holds a second manager transfer");
            transfer = call;
          } else if (call.contract === native && call.args[1] === wrapper) {
            relayFee += moved(call, native, from, wrapper);
          } else {
            referrerFee += moved(
              call,
              ntt.tokenAddress,
              from,
              referrer.toString()
            );
          }
        }
        if (transfer === undefined)
          throw new Error("The auth tree holds no manager transfer");

        const [transferSender, value, chain, to, shouldQueue] = transfer.args;
        if (
          asAddress(transferSender) !== from ||
          asNumber(chain) !== toChainId(destination.chain) ||
          !encoding.bytes.equals(asBytes(to), recipient.bytes()) ||
          asBoolean(shouldQueue)
        )
          throw new Error(
            "The auth tree's manager transfer is not the one this call requests"
          );
        const bridged = asBigint(value);
        if (bridged + referrerFee !== amount)
          throw new Error(
            `The auth tree bridges ${bridged} and pays the referrer ` +
              `${referrerFee}, not the ${amount} sent`
          );
        if (referrerFee * DBPS_DENOMINATOR > amount * referrerFeeDbps)
          throw new Error(
            `The auth tree pays the referrer ${referrerFee}, above ` +
              `${referrerFeeDbps} dbps of the ${amount} sent`
          );
        if (relayFee > quote.estimatedCost)
          throw new Error(
            `The auth tree pays the executor ${relayFee} stroops, above the ` +
              `${quote.estimatedCost} quoted`
          );
        await ntt.transferPolicy(from, bridged)(transfer.children);
      }
    );
  }

  /**
   * Returns zero on both counts, and neither is a rounded-down estimate.
   *
   * The route asks this of the *destination* chain's binding, to fill the
   * executor's `GasInstruction` for the delivery. Delivering on Stellar is a
   * Soroban `receive_message`, which has no `msg.value` to attach and no
   * caller-set gas limit: the relayer's cost is the resource fee its own
   * simulation computes.
   *
   * Measured on the localnet, that fee is not one number. A first delivery of a
   * plain transfer simulated at 270_527 stroops (11.8M instructions) against a
   * one-guardian set, and at 358_889 stroops (41.6M instructions) against a
   * 19-guardian set signed to mainnet's quorum of 13 — the signatures the core
   * recovers dominate the CPU budget, so the figure moves with the guardian set
   * that verifies the delivery. The network's own fee configuration then prices
   * both, and a localnet only approximates it.
   *
   * Solana answers with a real `msgValue` because its destination-side rent and
   * signature costs are protocol constants; Soroban's is a simulation result,
   * and what turns this into a number is simulating `receive_message` against
   * the destination at quote time rather than a constant measured elsewhere.
   * Nothing reaches this in any case: the route rejects a destination whose
   * executor capabilities do not list `ERN1`, and no quoter prices 61.
   */
  async estimateMsgValueAndGasLimit(
    _recipient: ChainAddress | undefined
  ): Promise<{ msgValue: bigint; gasLimit: bigint }> {
    return { msgValue: 0n, gasLimit: 0n };
  }

  /**
   * Resolves the executor's `payee` from the 32 raw bytes the signed quote
   * carries at `quote[24..56]`.
   *
   * The executor binds those bytes to `payee.to_payload()` and accepts
   * **either** an `AccountIdPublicKeyEd25519` or a `ContractIdHash`, so it is
   * no help in telling them apart: both readings of the same bytes pass its
   * check, and only one of them is where the relayer's fee actually lands. The
   * bytes are a contract id if a contract instance exists at them —
   * nothing else plausibly explains one being there — and an account otherwise.
   *
   * The remaining wrong turn is loud rather than silent: an account that does
   * not exist cannot receive a credit, so the transfer fails in simulation
   * instead of paying into a balance nobody holds the key to.
   */
  private async payee(payeeAddress: Uint8Array): Promise<string> {
    if (payeeAddress.length !== 32)
      throw new Error(
        `Expected a 32-byte quote payee, got ${payeeAddress.length} bytes`
      );

    const contract = StrKey.encodeContract(Buffer.from(payeeAddress));
    const { entries } = await this.provider.getLedgerEntries(
      new Contract(contract).getFootprint()
    );
    return entries.length > 0
      ? contract
      : StrKey.encodeEd25519PublicKey(Buffer.from(payeeAddress));
  }

  /** Returns the wrapper to invoke, resolving it only where one is actually needed. */
  private wrapper(): string {
    const address =
      this.wrapperAddress ?? STELLAR_ADDRESSES[this.network]?.nttWithExecutor;
    if (address === undefined)
      throw new Error(
        `No ntt-with-executor deployment for ${this.chain} on ${this.network}`
      );
    return address;
  }
}

/**
 * Returns the value a `transfer` of `contract` from `from` to `to` moves, with
 * nothing below it, and throws for any other call.
 */
const moved = (
  call: AuthorizedCall,
  contract: string,
  from: string,
  to: string
): bigint => {
  if (
    call.contract !== contract ||
    call.method !== "transfer" ||
    call.children.length > 0
  )
    throw new Error(
      `Unexpected call in the auth tree: ${call.contract}.${call.method}`
    );
  const sender = asAddress(call.args[0]);
  const recipient = asAddress(call.args[1]);
  const value = asBigint(call.args[2]);
  if (value < 0n)
    throw new Error(`The auth tree moves ${value} of ${contract}`);
  if (sender !== from || recipient !== to)
    throw new Error(
      `The auth tree moves ${contract} from ${sender} to ${recipient}; ` +
        `this call pays only ${to}, from ${from}`
    );
  return value;
};

/** `FeeArgs.dbps` is `u32` on the ABI but must fit the on-wire `u16` fee field. */
const MAX_U16 = 0xffffn;

/**
 * The `ntt-with-executor` fee denominator: `dbps` counts tenths of a basis
 * point, so 100_000 is 100%.
 */
const DBPS_DENOMINATOR = 100_000n;
