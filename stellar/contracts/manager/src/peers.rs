//! Peer management for cross-chain NTT Manager connections.
//!
//! Each peer represents an NTT Manager on another chain. Peers are identified
//! by their Wormhole chain ID and store the remote manager's address, token
//! decimals, and an independent inbound rate limit.

use soroban_ntt_client::{
    emit_inbound_transfer_limit_updated, emit_peer_updated, is_zero_bytes32, NttManagerError,
    RateLimitParams,
};
use soroban_sdk::{BytesN, Env};

use crate::{
    rate_limit::{trim_limit, untrim_limit, RateLimitResult},
    state::NttManagerPeer,
    storage::{InstanceStorage, PeerEntry},
    token_ops::get_token_decimals,
};

/// Retrieves peer configuration for a given chain.
///
/// Returns `None` if no peer is registered for the chain ID.
pub fn get_peer(env: &Env, chain_id: u32) -> Option<NttManagerPeer> {
    PeerEntry::new(env, chain_id).get()
}

/// Registers or updates a peer NTT Manager.
///
/// If the peer already exists, updates its address, decimals, and adjusts the
/// rate limit proportionally. New peers start with full inbound capacity.
/// `inbound_limit` is in token units.
///
/// # Errors
/// - `InvalidPeerChainIdZero` if chain_id is 0
/// - `InvalidPeerSameChainId` if chain_id matches this contract's chain
/// - `InvalidPeerZeroAddress` if address is all zeros
/// - `InvalidPeerDecimals` if decimals is 0 or exceeds 18
/// - `InvalidLimit` if `inbound_limit` is negative or too large once trimmed
/// - `NotInitialized` if the contract hasn't been initialized
pub fn set_peer(
    env: &Env,
    chain_id: u32,
    address: BytesN<32>,
    token_decimals: u32,
    inbound_limit: i128,
) -> Result<(), NttManagerError> {
    if chain_id == 0 {
        return Err(NttManagerError::InvalidPeerChainIdZero);
    }

    let storage = InstanceStorage::new(env);
    let our_chain_id = storage.chain_id()?;

    if chain_id == our_chain_id {
        return Err(NttManagerError::InvalidPeerSameChainId);
    }

    if is_zero_bytes32(&address) {
        return Err(NttManagerError::InvalidPeerZeroAddress);
    }

    if token_decimals == 0 || token_decimals > 18 {
        return Err(NttManagerError::InvalidPeerDecimals);
    }

    let our_decimals = get_token_decimals(env)?;
    let inbound_limit = trim_limit(inbound_limit, our_decimals)?;
    let entry = PeerEntry::new(env, chain_id);
    let duration = storage.rate_limit_duration();

    let (old_address, old_decimals, old_limit, peer) = match entry.get() {
        Some(mut existing) => {
            let old_address = existing.address.clone();
            let old_decimals = existing.token_decimals;
            let old_limit = existing.inbound_rate_limit.limit;
            existing.address = address.clone();
            existing.token_decimals = token_decimals;
            existing
                .inbound_rate_limit
                .set_limit(inbound_limit, env, duration);
            (old_address, old_decimals, old_limit, existing)
        }
        None => (
            BytesN::from_array(env, &[0u8; 32]),
            0,
            0,
            NttManagerPeer {
                address: address.clone(),
                token_decimals,
                inbound_rate_limit: RateLimitParams::new(inbound_limit, env),
            },
        ),
    };

    entry.set(&peer);
    emit_inbound_transfer_limit_updated(
        env,
        chain_id,
        untrim_limit(old_limit, our_decimals)?,
        untrim_limit(inbound_limit, our_decimals)?,
    );
    emit_peer_updated(env, chain_id, &old_address, old_decimals, &address, token_decimals);
    Ok(())
}

/// Updates the inbound rate limit for an existing peer, given in token units.
///
/// Adjusts capacity proportionally when changing the limit.
///
/// # Errors
/// - `PeerNotFound` if no peer is registered for the chain ID
/// - `InvalidLimit` if `limit` is negative or too large once trimmed
pub fn set_inbound_limit(env: &Env, chain_id: u32, limit: i128) -> Result<(), NttManagerError> {
    let entry = PeerEntry::new(env, chain_id);
    let mut peer = entry.get_or_err()?;
    let decimals = get_token_decimals(env)?;
    let limit = trim_limit(limit, decimals)?;
    let old_limit = peer.inbound_rate_limit.limit;
    let duration = InstanceStorage::new(env).rate_limit_duration();
    peer.inbound_rate_limit.set_limit(limit, env, duration);
    entry.set(&peer);
    emit_inbound_transfer_limit_updated(
        env,
        chain_id,
        untrim_limit(old_limit, decimals)?,
        untrim_limit(limit, decimals)?,
    );
    Ok(())
}

/// Validates that a message source matches the registered peer.
///
/// Used during inbound transfer processing to ensure messages originate
/// from the expected NTT Manager on the source chain.
///
/// # Errors
/// - `PeerNotFound` if no peer is registered for the chain ID
/// - `InvalidPeer` if the source address doesn't match the registered peer
pub fn verify_peer(
    env: &Env,
    chain_id: u32,
    source_address: &BytesN<32>,
) -> Result<(), NttManagerError> {
    let peer = PeerEntry::new(env, chain_id).get_or_err()?;
    if peer.address != *source_address {
        return Err(NttManagerError::InvalidPeer);
    }
    Ok(())
}

/// Refills the inbound rate limit for a specific peer chain.
///
/// Called when an outbound transfer consumes outbound capacity, to implement
/// backflow: inbound capacity from that chain increases. This maintains
/// balance and prevents rate limit deadlocks. Does nothing if no peer exists
/// for the chain ID.
pub fn refill_inbound(env: &Env, chain_id: u32, amount: u64) {
    let entry = PeerEntry::new(env, chain_id);
    if let Some(mut peer) = entry.get() {
        let duration = InstanceStorage::new(env).rate_limit_duration();
        peer.inbound_rate_limit.refill(amount, env, duration);
        entry.set(&peer);
    }
}

/// Attempts to consume inbound rate limit capacity for a transfer.
///
/// Checks if the peer's inbound rate limit can accommodate the transfer amount.
/// Returns `Consumed` if successful (capacity used), or `Delayed(timestamp)` if
/// the caller should queue. Only persists the updated capacity when consumed —
/// the peer is re-saved because the rate limit is nested within it.
///
/// # Errors
/// - `PeerNotFound` if no peer is registered for the chain ID
pub fn consume_or_delay_inbound(
    env: &Env,
    chain_id: u32,
    amount: u64,
) -> Result<RateLimitResult, NttManagerError> {
    let entry = PeerEntry::new(env, chain_id);
    let mut peer = entry.get_or_err()?;
    let duration = InstanceStorage::new(env).rate_limit_duration();
    let result = match peer
        .inbound_rate_limit
        .consume_or_delay(amount, env, duration)
    {
        Some(release_timestamp) => RateLimitResult::Delayed(release_timestamp),
        None => RateLimitResult::Consumed,
    };

    if matches!(result, RateLimitResult::Consumed) {
        entry.set(&peer);
    }

    Ok(result)
}
