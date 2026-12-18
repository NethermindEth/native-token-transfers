# Stellar NTT SDK

`@wormhole-foundation/sdk-stellar-ntt` binds the Soroban NTT manager, the Wormhole transceiver, and the `ntt-with-executor` wrapper for the Wormhole TypeScript SDK. For the contracts themselves, see the [Stellar NTT README](../README.md).

## Installation

```bash
npm install @wormhole-foundation/sdk-stellar-ntt @stellar/stellar-sdk
```

Importing the package registers nothing. Call `register()` once before asking the SDK for the `Ntt` or `NttWithExecutor` protocol on Stellar, as with the other NTT platform packages:

```ts
import { register } from "@wormhole-foundation/sdk-stellar-ntt";

register();
```

`@stellar/stellar-sdk` is a peer dependency, as it is for `@wormhole-foundation/sdk-stellar`, so the app installs the one copy that the binding and the platform share. The binding builds transactions that the platform's RPC client checks with `instanceof`, which fails across two copies.

## Bound an RPC client you build

A binding makes every call on the RPC client it was built with. A client from the platform's `getRpc` cancels each request after 30 seconds, but an `rpc.Server` that the app builds itself has no time limit, so a stalled RPC can hang a binding call. Give such a client the same bound:

```ts
rpc.httpClient.interceptors.request.use((request) => ({
  signal: AbortSignal.timeout(30_000),
  ...request,
}));
```

The interceptor has no effect with `@stellar/stellar-sdk/no-axios`, whose client sets its own signal on each request.

## Transaction checks

Every write builds a transaction, simulates it, and yields it for the signer to sign and submit. The signer signs only the envelope, and that one signature authorizes every source-account entry in the auth tree the simulation recorded. `StellarNtt.prepare` builds every write in this package, so it checks the auth tree and the fee before it returns a transaction.

`prepare` rejects a transaction in the following cases:

- The simulation recorded an auth entry for an address other than the source account. The error names the address that would have to sign.
- The simulation recorded more than one auth entry, or an entry whose root is not the call that was built.
- The auth tree holds a call the write has no reason to make. Every write other than a transfer authorizes nothing below its own call. A transfer authorizes only the token's `transfer` or `burn` and native `transfer` calls, all from the sender, or from the payer of a queued transfer's completion. The token goes only to the manager, and XLM only to the configured Wormhole transceiver. The manager pays every enabled transceiver that quotes a fee, so a manager with more than one fee-charging transceiver cannot transfer through this binding.
- A transfer moves more of the token than its amount, which is zero for a queued transfer's completion, or pays its transceivers more XLM than `maxFee`. When the token is XLM, its custody counts against the amount. An executor transfer pays at most the quote's estimated cost in XLM toward the executor's fee.
- An executor transfer authorizes anything but the referrer fee to the quote's referrer, one manager transfer, and the executor's XLM fee to the wrapper. The wrapper pays the executor as itself, so the sender's auth does not name the manager sequence the executor's request carries. The manager transfer has to carry the sender, the destination chain and recipient, and a `should_queue` of `false`, and with the referrer fee it has to add up to the amount. The referrer fee is at most the quote's `referrerFeeDbps` of the amount.
- The fee is above `maxFee`.

## Raise the fee cap

The RPC sets the resource fee from its simulation, with no cap of its own. `maxFee` caps the whole fee, in stroops, and defaults to 50,000,000 (5 XLM). It also caps, separately, the XLM a transfer pays its transceivers. The signer from `getStellarSigner` caps the fee too, at 5 XLM by default. To prepare and sign a write that is known to cost more, raise both caps:

```ts
ntt.maxFee = 100_000_000n; // 10 XLM
const signer = await getStellarSigner(rpc, secret, { maxFee: 100_000_000n });
```

The transceiver and executor bindings prepare their writes through the manager binding, so its `maxFee` applies to them too.

## Restore archived state

When a write touches persistent state that has been archived, the transaction restores that state before the write runs, and its resource fee pays for the restoration. If that pushes the fee above `maxFee`, the error says that restoring archived entries caused it. To fix it, restore those entries in a separate `restoreFootprint` transaction, signed with `@stellar/stellar-sdk` directly because `StellarSigner` signs only a transaction with one `invokeHostFunction` operation, and then prepare the write again.

## Redeem a transfer

The manager pays only a recipient recorded on the core address registry, because an NTT message carries the recipient's one-way `hash_address`. When a transfer names the payer of `redeem` as its recipient and the receive simulation fails with `RecipientNotRegistered`, `redeem` yields a `recordAddress` transaction for the payer and then the receive again. The transceiver checks the VAA and replay, and the manager checks the peer and the threshold, before the manager resolves the recipient. So `redeem` yields no `recordAddress` for a VAA that fails one of those checks or has not yet met the threshold. Any other recipient, such as a `C…` contract or a transfer someone else redeems, has to be recorded first with `recordAddress`.

Submit each transaction `redeem` yields and wait until it lands before you resume the generator, as `signSendWait` does. A receive simulated before the record lands fails with the `RecipientNotRegistered` guidance.

## Find a queued transfer

A queued transfer is completed or cancelled by its sender and a per-sender queue id. `getTransferResult(hash)` reads the sequence, the queued flag, the digest and that queue id from the confirmed transaction, given the hash that `signSendWait` or `signAndSend` returned. It reads the transaction's return value, so it works only while the RPC still holds the transaction.

## Replace a transceiver

The manager keeps a removed transceiver's registry index and disables it. A binding still configured with that transceiver fails to redeem with `TransceiverNotEnabled` (80), and `verifyAddresses` reports the enabled transceiver to configure instead.

A new transceiver has a new emitter, its raw contract id. It needs `set_peer` for every peer chain, and every peer chain has to register that id. A peer chain that registered the old transceiver can do that only with a new transceiver of its own, because a transceiver peer is set once on every chain. Upgrading the transceiver in place keeps its address and its peers and needs no config change, so prefer an upgrade.

A stale config also fails every transfer in `prepare` once the new transceiver charges a fee, because the binding pays XLM only to the configured transceiver. While both transceivers are enabled, a transfer through this binding fails in `prepare` if both charge a fee, as described in [Transaction checks](#transaction-checks).

## Name Stellar addresses

One Stellar contract has two 32-byte forms. The core identifies an emitter by its raw contract id, and NTT messages and manager peers carry the `hash_address`, the keccak256 hash of the StrKey text that `StellarAddress.toUniversalAddress()` returns. Each call takes one of them:

- A recipient on Stellar is its `hash_address`. Build it as a `StellarAddress`, for example with `Wormhole.chainAddress("Stellar", text)`, which checks the StrKey. `toUniversal("Stellar", text)` hashes the text without checking it, so a mistyped, lowercase, or muxed `M…` address gives a hash that no address can be recorded under. Raw bytes, such as a key or a contract id, are kept unhashed and are never a `hash_address`. Tokens sent to either can never be redeemed. A direct `transfer` call on another chain encodes whatever destination it is given, so pass it a `StellarAddress`.
- A peer chain registers the Stellar manager by its `hash_address`, `StellarAddress.toUniversalAddress()`.
- A peer chain registers the Stellar transceiver by the raw contract id that `StellarNttWormholeTransceiver.getAddress()` returns, never by its `hash_address`. In general, register each transceiver peer with what the peer chain's own binding returns from `getAddress()` on its Wormhole transceiver, as the NTT CLI's `push` command does. A transceiver peer is set once on every chain (`PeerAlreadySet`), so a wrong one is corrected on the chain that holds it, by upgrading its transceiver to code that can overwrite a peer.
