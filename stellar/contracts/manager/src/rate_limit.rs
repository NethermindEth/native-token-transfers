use soroban_ntt_client::{NttManagerError, TrimmedAmount};
use soroban_sdk::{contracttype, Env};

use crate::storage::InstanceStorage;

/// Result of attempting to consume rate limit capacity.
#[derive(Clone, Debug, PartialEq, Eq)]
#[contracttype]
pub enum RateLimitResult {
    /// Transfer can proceed immediately; capacity was consumed.
    Consumed,
    /// Transfer must be queued until the specified timestamp.
    Delayed(u64),
}

/// Attempts to consume outbound rate limit capacity.
///
/// If consumed, updates storage. If delayed, returns the release timestamp
/// without modifying storage — the caller decides whether to queue.
pub fn consume_or_delay_outbound(env: &Env, amount: u64) -> RateLimitResult {
    let storage = InstanceStorage::new(env);
    let mut rate_limit = storage.outbound_rate_limit();
    let duration = storage.rate_limit_duration();
    let result = match rate_limit.consume_or_delay(amount, env, duration) {
        Some(release_timestamp) => RateLimitResult::Delayed(release_timestamp),
        None => RateLimitResult::Consumed,
    };

    if matches!(result, RateLimitResult::Consumed) {
        storage.set_outbound_rate_limit(&rate_limit);
    }

    result
}

/// Refills outbound capacity when an inbound transfer consumes inbound capacity.
pub fn refill_outbound(env: &Env, amount: u64) {
    let storage = InstanceStorage::new(env);
    let mut rate_limit = storage.outbound_rate_limit();
    let duration = storage.rate_limit_duration();
    rate_limit.refill(amount, env, duration);
    storage.set_outbound_rate_limit(&rate_limit);
}

/// Converts a limit in token units into the `min(8, decimals)` units the rate
/// limiter keeps, rounding down as EVM does.
///
/// Returns `InvalidLimit` if `limit` is negative or does not fit a `u64` once
/// trimmed.
pub fn trim_limit(limit: i128, decimals: u8) -> Result<u64, NttManagerError> {
    u128::try_from(limit)
        .ok()
        .and_then(|limit| TrimmedAmount::trim(limit, decimals, decimals).ok())
        .map(|(trimmed, _)| trimmed.amount)
        .ok_or(NttManagerError::InvalidLimit)
}

/// Expands a rate-limiter value back into token units.
///
/// Returns `AmountOverflow` if the result does not fit an `i128`.
pub fn untrim_limit(value: u64, decimals: u8) -> Result<i128, NttManagerError> {
    let trimmed = TrimmedAmount::new(value, TrimmedAmount::MAX_DECIMALS.min(decimals))?;
    i128::try_from(trimmed.untrim(decimals)).map_err(|_| NttManagerError::AmountOverflow)
}
