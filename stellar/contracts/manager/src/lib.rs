#![no_std]

mod inbound;
mod outbound;
mod peers;
mod rate_limit;
mod state;
mod storage;
mod token_ops;
mod transceivers;

use inbound::{
    attestation_received_internal, complete_inbound_queued_transfer, count_valid_attestations,
    execute_msg_internal,
};
use outbound::{
    cancel_outbound_queued_transfer, complete_outbound_queued_transfer, transfer_internal,
};
use peers::{set_inbound_limit as set_inbound_limit_internal, set_peer as set_peer_internal};
use rate_limit::{trim_limit, untrim_limit};
use soroban_ntt_client::{
    emit_outbound_transfer_limit_updated, validate_chain_id, AttestationInfo,
    InboundQueuedTransfer, NttManagerError, NttManagerInterface, NttManagerPeer,
    OutboundQueuedTransfer, RateLimitParams, RateLimiterInterface, TransceiverClient,
    TransceiverFee, TrimmedAmount,
};
use soroban_sdk::{
    contract, contractimpl, panic_with_error, token, Address, Bytes, BytesN, Env, Vec,
};
pub use state::AttestationResult;
use state::{Mode, TransferResult};
use stellar_access::ownable::{self, Ownable};
use stellar_contract_utils::pausable::{self, Pausable};
use stellar_macros::{only_owner, when_not_paused, when_paused};
use storage::{
    AttestationEntry, InboundQueueEntry, InstanceStorage, OutboundQueueEntry,
    OutboundQueueNonceEntry, PeerEntry, TransceiverEntry,
};
use token_ops::{get_token_decimals, query_token_decimals};
use transceivers::{
    check_threshold_invariants, get_enabled_transceivers,
    remove_transceiver as remove_transceiver_internal, set_threshold_value,
    set_transceiver as set_transceiver_internal, Bitmap, TransceiverInfo,
};

/// NTT Manager contract for cross-chain native token transfers.
///
/// Coordinates token locking/burning, message sequencing, and transceiver
/// attestation for secure cross-chain transfers via the Wormhole protocol.
#[contract]
pub struct ManagerContract;

#[contractimpl]
impl ManagerContract {
    /// Initializes the NTT Manager with the given configuration.
    ///
    /// Sets up:
    /// - Owner and token configuration
    /// - Operating mode (locking or burning)
    /// - Rate limiting parameters with configurable duration
    /// - Initial sequence number and counters
    ///
    /// The token's decimals are queried so that an address that is not a token,
    /// or a token with more than 255 decimals, fails the deploy, and to trim
    /// `outbound_limit`, which is in token units.
    #[allow(clippy::too_many_arguments)]
    pub fn __constructor(
        env: Env,
        owner: Address,
        token: Address,
        mode: Mode,
        chain_id: u32,
        outbound_limit: i128,
        rate_limit_duration: u64,
        wormhole_core: Address,
    ) {
        let decimals =
            query_token_decimals(&env, &token).unwrap_or_else(|err| panic_with_error!(&env, err));
        let storage = InstanceStorage::new(&env);

        if chain_id == 0 {
            panic_with_error!(&env, NttManagerError::InvalidChainIdZero);
        }
        if validate_chain_id(chain_id).is_none() {
            panic_with_error!(&env, NttManagerError::ChainIdTooLarge);
        }
        if rate_limit_duration == 0 {
            panic_with_error!(&env, NttManagerError::RateLimitNotInitialized);
        }
        let outbound_limit =
            trim_limit(outbound_limit, decimals).unwrap_or_else(|err| panic_with_error!(&env, err));

        ownable::set_owner(&env, &owner);
        storage.set_token(&token);
        storage.set_wormhole_core(&wormhole_core);
        storage.set_mode(&mode);
        storage.set_chain_id(chain_id);
        storage.set_threshold(0);
        storage.set_next_sequence(1);
        storage.set_version(1);
        storage.set_transceiver_count(0);
        storage.set_enabled_bitmap(0);
        storage.set_rate_limit_duration(rate_limit_duration);
        storage.set_outbound_rate_limit(&RateLimitParams::new(outbound_limit, &env));
        let outbound_limit = untrim_limit(outbound_limit, decimals)
            .unwrap_or_else(|err| panic_with_error!(&env, err));
        emit_outbound_transfer_limit_updated(&env, 0, outbound_limit);
    }

    /// Transfers the pauser capability to a new address.
    ///
    /// Callable by either the contract owner or the current pauser (if set).
    /// Pass `None` to remove the pauser role entirely, leaving `pause` as an
    /// owner-only capability.
    pub fn transfer_pauser(
        env: Env,
        caller: Address,
        new_pauser: Option<Address>,
    ) -> Result<(), NttManagerError> {
        let storage = InstanceStorage::new(&env);
        storage.require_admin_or_pauser(&caller)?;
        storage.set_pauser(new_pauser.as_ref());
        Ok(())
    }

    /// Returns the designated pauser address, if one has been set.
    ///
    /// When set, this address can pause the contract (emergency stop)
    /// independently of the owner. Only the owner can unpause. Returns `None`
    /// if no pauser has been configured.
    pub fn get_pauser(env: Env) -> Option<Address> {
        InstanceStorage::new(&env).pauser()
    }

    /// Returns the Wormhole core contract used to resolve inbound recipients.
    pub fn get_wormhole_core(env: Env) -> Result<Address, NttManagerError> {
        InstanceStorage::new(&env).wormhole_core()
    }

    /// Returns the total number of registered transceivers (enabled or disabled).
    pub fn get_transceiver_count(env: Env) -> u32 {
        InstanceStorage::new(&env).transceiver_count()
    }

    /// Returns a bitmap where bit N is set if transceiver index N is enabled.
    pub fn get_enabled_bitmap(env: Env) -> u64 {
        InstanceStorage::new(&env).enabled_bitmap()
    }

    /// Returns transceiver metadata by its permanent index.
    /// Returns `None` if no transceiver exists at the given index.
    pub fn get_transceiver_info(env: Env, index: u32) -> Option<TransceiverInfo> {
        TransceiverEntry::new(&env, index).get()
    }

    /// Computes the effective transfer amount after decimal normalization.
    ///
    /// Returns `(trimmed_amount, dust)` where `trimmed_amount` is what the
    /// recipient receives and `dust` is the precision lost to decimal
    /// differences between the local and peer token. Delivery fees are quoted
    /// separately via `quote_delivery_price`.
    ///
    /// # Errors
    /// - `ZeroAmount` if `amount` is zero or negative, or trims to zero
    /// - `PeerNotFound` if no peer is registered for `recipient_chain`
    /// - `NotInitialized` if the token is not set
    pub fn quote_transfer(
        env: Env,
        amount: i128,
        recipient_chain: u32,
    ) -> Result<(u64, u64), NttManagerError> {
        validate_chain_id(recipient_chain).ok_or(NttManagerError::ChainIdTooLarge)?;

        if amount <= 0 {
            return Err(NttManagerError::ZeroAmount);
        }

        let peer = PeerEntry::new(&env, recipient_chain).get_or_err()?;

        let our_decimals = get_token_decimals(&env)?;

        let (trimmed, dust) =
            TrimmedAmount::trim(amount as u128, our_decimals, peer.token_decimals as u8)?;
        if trimmed.is_zero() {
            return Err(NttManagerError::ZeroAmount);
        }
        // `transfer` also rejects an amount whose rate-limit value overflows.
        trimmed.shift(our_decimals)?;

        Ok((trimmed.amount, dust as u64))
    }

    /// Quotes the delivery fee for each enabled transceiver.
    ///
    /// Returns one [`TransceiverFee`] per enabled transceiver, in registry
    /// order. A transceiver whose quote call fails yields `fee: None` rather
    /// than failing the whole query, so the caller can see which transceiver
    /// is unavailable. A transfer pays every quote, so it fails with
    /// `TransceiverCallFailed` while any fee is `None`.
    ///
    /// Makes one cross-contract call per enabled transceiver, so cost scales
    /// linearly with the registry size; intended as an off-chain query rather
    /// than a hot on-chain path.
    ///
    /// # Errors
    /// - `ChainIdTooLarge` if `recipient_chain` exceeds the Wormhole range
    pub fn quote_delivery_price(
        env: Env,
        recipient_chain: u32,
    ) -> Result<Vec<TransceiverFee>, NttManagerError> {
        validate_chain_id(recipient_chain).ok_or(NttManagerError::ChainIdTooLarge)?;

        let mut fees = Vec::new(&env);
        for transceiver in get_enabled_transceivers(&env)?.iter() {
            let fee = match TransceiverClient::new(&env, &transceiver)
                .try_quote_delivery_price(&recipient_chain)
            {
                Ok(Ok(fee)) => Some(fee),
                _ => None,
            };
            fees.push_back(TransceiverFee { transceiver, fee });
        }
        Ok(fees)
    }

    /// Returns the rate limit duration in seconds.
    ///
    /// Defaults to 86400 (24 hours) if not explicitly set.
    pub fn get_rate_limit_duration(env: Env) -> u64 {
        InstanceStorage::new(&env).rate_limit_duration()
    }

    /// Upgrades the contract to a new WASM implementation.
    ///
    /// The new WASM must be previously installed on the network. After upgrade,
    /// the contract uses the new code for all subsequent invocations while
    /// preserving existing state. Restricted to the contract owner.
    #[only_owner]
    pub fn upgrade(env: Env, new_wasm_hash: BytesN<32>) -> Result<(), NttManagerError> {
        env.deployer().update_current_contract_wasm(new_wasm_hash);
        Ok(())
    }

    /// Hands the admin role of a Stellar Asset Contract token to `new_admin`.
    ///
    /// Burning mode needs the manager to be the token admin, and only the
    /// manager can call `set_admin` for itself. Restricted to the owner while
    /// paused, as Solana gates its token-authority handoff. The call traps
    /// unless the manager is the token admin, and on a token without
    /// `set_admin`; such tokens control their minters themselves.
    ///
    /// # Errors
    /// - `NotInitialized` if the token is not set
    #[only_owner]
    #[when_paused]
    pub fn set_token_admin(env: Env, new_admin: Address) -> Result<(), NttManagerError> {
        let token = InstanceStorage::new(&env).token()?;
        token::StellarAssetClient::new(&env, &token).set_admin(&new_admin);
        Ok(())
    }

    /// Validates critical contract invariants.
    ///
    /// Permissionless check that verifies:
    /// - INV-023: `threshold <= enabled_transceiver_count`
    /// - INV-024: `threshold > 0` when transceivers exist
    ///
    /// # Errors
    /// - `ThresholdTooHigh` if threshold exceeds enabled count
    /// - `ZeroThreshold` if transceivers exist but threshold is 0
    pub fn validate_invariants(env: Env) -> Result<(), NttManagerError> {
        check_threshold_invariants(&env)
    }
}

#[contractimpl(contracttrait)]
impl Ownable for ManagerContract {
    // Without an owner nothing could unpause or upgrade, while the pauser can still pause.
    fn renounce_ownership(env: &Env) {
        panic_with_error!(env, NttManagerError::CannotRenounceOwnership);
    }
}

#[contractimpl(contracttrait)]
impl Pausable for ManagerContract {
    // Owner-or-pauser can pause (emergency stop); only the owner can unpause.
    // Matches EVM `ManagerBase`: a compromised pauser can DoS but cannot resume.
    fn pause(env: &Env, caller: Address) {
        if let Err(e) = InstanceStorage::new(env).require_admin_or_pauser(&caller) {
            panic_with_error!(env, e);
        }
        pausable::pause(env);
    }

    fn unpause(env: &Env, _caller: Address) {
        ownable::enforce_owner_auth(env);
        pausable::unpause(env);
    }
}

#[contractimpl]
impl NttManagerInterface for ManagerContract {
    #[when_not_paused]
    fn transfer(
        env: Env,
        sender: Address,
        amount: i128,
        recipient_chain: u32,
        recipient: BytesN<32>,
        should_queue: bool,
    ) -> Result<TransferResult, NttManagerError> {
        sender.require_auth();
        validate_chain_id(recipient_chain).ok_or(NttManagerError::ChainIdTooLarge)?;
        transfer_internal(
            &env,
            &sender,
            amount,
            recipient_chain,
            &recipient,
            should_queue,
            None,
        )
    }

    #[when_not_paused]
    fn transfer_with_payload(
        env: Env,
        sender: Address,
        amount: i128,
        recipient_chain: u32,
        recipient: BytesN<32>,
        should_queue: bool,
        additional_payload: Bytes,
    ) -> Result<TransferResult, NttManagerError> {
        sender.require_auth();
        validate_chain_id(recipient_chain).ok_or(NttManagerError::ChainIdTooLarge)?;
        transfer_internal(
            &env,
            &sender,
            amount,
            recipient_chain,
            &recipient,
            should_queue,
            Some(additional_payload),
        )
    }

    #[when_not_paused]
    fn complete_queued_transfer(
        env: Env,
        payer: Address,
        sender: Address,
        id: u64,
    ) -> Result<TransferResult, NttManagerError> {
        payer.require_auth();
        complete_outbound_queued_transfer(&env, &payer, &sender, id)
    }

    #[when_not_paused]
    fn cancel_queued_transfer(env: Env, sender: Address, id: u64) -> Result<(), NttManagerError> {
        sender.require_auth();
        cancel_outbound_queued_transfer(&env, &sender, id)
    }

    #[when_not_paused]
    fn complete_inbound_transfer(env: Env, digest: BytesN<32>) -> Result<(), NttManagerError> {
        complete_inbound_queued_transfer(&env, &digest)
    }

    #[when_not_paused]
    fn attestation_received(
        env: Env,
        transceiver: Address,
        source_chain: u32,
        source_ntt_manager: BytesN<32>,
        payload: Bytes,
    ) -> Result<AttestationResult, NttManagerError> {
        transceiver.require_auth();
        validate_chain_id(source_chain).ok_or(NttManagerError::ChainIdTooLarge)?;
        attestation_received_internal(
            &env,
            &transceiver,
            source_chain,
            &source_ntt_manager,
            &payload,
        )
    }

    #[when_not_paused]
    fn execute_msg(
        env: Env,
        source_chain: u32,
        source_ntt_manager: BytesN<32>,
        payload: Bytes,
    ) -> Result<AttestationResult, NttManagerError> {
        validate_chain_id(source_chain).ok_or(NttManagerError::ChainIdTooLarge)?;
        execute_msg_internal(&env, source_chain, &source_ntt_manager, &payload)
    }

    fn token_decimals(env: Env) -> Result<u32, NttManagerError> {
        get_token_decimals(&env).map(u32::from)
    }

    fn get_peer(env: Env, chain_id: u32) -> Option<NttManagerPeer> {
        PeerEntry::new(&env, chain_id).get()
    }

    #[only_owner]
    fn set_peer(
        env: Env,
        chain_id: u32,
        peer_address: BytesN<32>,
        token_decimals: u32,
        inbound_limit: i128,
    ) -> Result<(), NttManagerError> {
        validate_chain_id(chain_id).ok_or(NttManagerError::ChainIdTooLarge)?;
        set_peer_internal(&env, chain_id, peer_address, token_decimals, inbound_limit)
    }

    #[only_owner]
    fn set_outbound_limit(env: Env, limit: i128) -> Result<(), NttManagerError> {
        let decimals = get_token_decimals(&env)?;
        let limit = trim_limit(limit, decimals)?;
        let storage = InstanceStorage::new(&env);
        let mut rate_limit_params = storage.outbound_rate_limit();
        let old_limit = rate_limit_params.limit;
        rate_limit_params.set_limit(limit, &env, storage.rate_limit_duration());
        storage.set_outbound_rate_limit(&rate_limit_params);
        emit_outbound_transfer_limit_updated(
            &env,
            untrim_limit(old_limit, decimals)?,
            untrim_limit(limit, decimals)?,
        );
        Ok(())
    }

    #[only_owner]
    fn set_inbound_limit(env: Env, chain_id: u32, limit: i128) -> Result<(), NttManagerError> {
        validate_chain_id(chain_id).ok_or(NttManagerError::ChainIdTooLarge)?;
        set_inbound_limit_internal(&env, chain_id, limit)
    }

    #[only_owner]
    fn set_threshold(env: Env, threshold: u32) -> Result<(), NttManagerError> {
        set_threshold_value(&env, threshold)
    }

    #[only_owner]
    fn set_transceiver(env: Env, transceiver: Address) -> Result<u32, NttManagerError> {
        set_transceiver_internal(&env, transceiver)
    }

    #[only_owner]
    fn remove_transceiver(env: Env, transceiver: Address) -> Result<(), NttManagerError> {
        remove_transceiver_internal(&env, &transceiver)
    }

    fn is_message_executed(env: Env, digest: BytesN<32>) -> bool {
        AttestationEntry::new(&env, digest)
            .get()
            .map(|a| a.executed)
            .unwrap_or(false)
    }

    fn message_attestations(env: Env, digest: BytesN<32>) -> u32 {
        AttestationEntry::new(&env, digest)
            .get()
            .map(|a| count_valid_attestations(&env, &a).0)
            .unwrap_or(0)
    }

    fn is_message_approved(env: Env, digest: BytesN<32>) -> bool {
        AttestationEntry::new(&env, digest).get().is_some_and(|a| {
            let (count, threshold) = count_valid_attestations(&env, &a);
            threshold > 0 && count >= threshold
        })
    }

    fn transceiver_attested_to_message(env: Env, digest: BytesN<32>, index: u32) -> bool {
        AttestationEntry::new(&env, digest)
            .get()
            .is_some_and(|a| Bitmap(a.attested_transceivers).is_set(index).unwrap_or(false))
    }

    fn get_next_sequence(env: Env) -> u64 {
        InstanceStorage::new(&env).next_sequence()
    }

    fn get_mode(env: Env) -> Result<Mode, NttManagerError> {
        InstanceStorage::new(&env).mode()
    }

    fn get_threshold(env: Env) -> u32 {
        InstanceStorage::new(&env).threshold()
    }

    fn get_token(env: Env) -> Result<Address, NttManagerError> {
        InstanceStorage::new(&env).token()
    }

    fn get_chain_id(env: Env) -> Result<u32, NttManagerError> {
        InstanceStorage::new(&env).chain_id()
    }

    fn get_attestation_info(env: Env, digest: BytesN<32>) -> Option<AttestationInfo> {
        AttestationEntry::new(&env, digest).get()
    }

    fn get_version(env: Env) -> u32 {
        InstanceStorage::new(&env).version()
    }
}

#[contractimpl]
impl RateLimiterInterface for ManagerContract {
    fn get_outbound_limit(env: Env) -> Result<i128, NttManagerError> {
        let limit = InstanceStorage::new(&env).outbound_rate_limit().limit;
        untrim_limit(limit, get_token_decimals(&env)?)
    }

    fn get_outbound_capacity(env: Env) -> Result<i128, NttManagerError> {
        let storage = InstanceStorage::new(&env);
        let capacity = storage
            .outbound_rate_limit()
            .capacity_at(&env, storage.rate_limit_duration());
        untrim_limit(capacity, get_token_decimals(&env)?)
    }

    fn get_inbound_capacity(env: Env, chain_id: u32) -> Result<Option<i128>, NttManagerError> {
        let duration = InstanceStorage::new(&env).rate_limit_duration();
        PeerEntry::new(&env, chain_id)
            .get()
            .map(|peer| {
                let capacity = peer.inbound_rate_limit.capacity_at(&env, duration);
                untrim_limit(capacity, get_token_decimals(&env)?)
            })
            .transpose()
    }

    fn get_inbound_limit(env: Env, chain_id: u32) -> Result<Option<i128>, NttManagerError> {
        PeerEntry::new(&env, chain_id)
            .get()
            .map(|peer| untrim_limit(peer.inbound_rate_limit.limit, get_token_decimals(&env)?))
            .transpose()
    }

    fn get_outbound_queue_item(
        env: Env,
        sender: Address,
        id: u64,
    ) -> Option<OutboundQueuedTransfer> {
        OutboundQueueEntry::new(&env, &sender, id).get()
    }

    fn get_outbound_queue_nonce(env: Env, sender: Address) -> u64 {
        OutboundQueueNonceEntry::new(&env, &sender).get_or_default()
    }

    fn get_inbound_queue_item(env: Env, digest: BytesN<32>) -> Option<InboundQueuedTransfer> {
        InboundQueueEntry::new(&env, digest).get()
    }
}
