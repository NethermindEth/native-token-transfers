use soroban_sdk::{contractclient, contracttype, Address, BytesN, Env};

use crate::{
    types::{InboundQueuedTransfer, OutboundQueuedTransfer},
    NttManagerError,
};

/// Token bucket rate limiter for controlling transfer throughput.
///
/// Capacity refills linearly over the configured duration. For example,
/// with `limit=1000` and `duration=86400` (24h), capacity refills at
/// ~0.0116 tokens per second. Amounts are in `min(8, token decimals)` units.
#[derive(Clone, Debug, PartialEq, Eq)]
#[contracttype]
pub struct RateLimitParams {
    /// Maximum capacity (bucket size).
    pub limit: u64,
    /// Capacity remaining at `last_tx_timestamp`.
    pub current_capacity: u64,
    /// Timestamp of the last capacity update.
    pub last_tx_timestamp: u64,
}

impl RateLimitParams {
    /// Creates a new rate limiter with full capacity.
    pub fn new(limit: u64, env: &Env) -> Self {
        Self {
            limit,
            current_capacity: limit,
            last_tx_timestamp: env.ledger().timestamp(),
        }
    }

    /// Calculates current capacity accounting for time-based refill.
    ///
    /// Uses the configured rate limit duration for the refill period.
    pub fn capacity_at(&self, env: &Env, duration: u64) -> u64 {
        let now = env.ledger().timestamp();
        let time_passed = now.saturating_sub(self.last_tx_timestamp);
        let refill_u128 = (self.limit as u128) * (time_passed as u128) / (duration as u128);
        let refill = refill_u128.min(self.limit as u128) as u64;

        self.current_capacity.saturating_add(refill).min(self.limit)
    }

    /// Attempts to consume capacity for a transfer.
    ///
    /// Returns `None` if sufficient capacity exists. Otherwise leaves the bucket
    /// untouched and returns `Some(timestamp)` a full `duration` from now,
    /// whatever the deficit, as on EVM, Solana and Sui.
    pub fn consume_or_delay(&mut self, amount: u64, env: &Env, duration: u64) -> Option<u64> {
        let now = env.ledger().timestamp();
        let capacity = self.capacity_at(env, duration);

        if capacity >= amount {
            self.current_capacity = capacity - amount;
            self.last_tx_timestamp = now;
            None
        } else {
            Some(now.saturating_add(duration))
        }
    }

    /// Adds capacity back to the bucket (backflow from reverse transfers).
    ///
    /// Inbound transfers refill outbound capacity and vice versa. Capacity
    /// is capped at `limit`.
    pub fn refill(&mut self, amount: u64, env: &Env, duration: u64) {
        let now = env.ledger().timestamp();
        let current = self.capacity_at(env, duration);
        self.current_capacity = current.saturating_add(amount).min(self.limit);
        self.last_tx_timestamp = now;
    }

    /// Updates the rate limit, adjusting capacity proportionally.
    ///
    /// Preserves the amount already consumed (`limit - capacity`) so that
    /// changing the limit doesn't instantly create or destroy usable capacity.
    /// For example, if 300 of 1000 was consumed and the limit increases to
    /// 2000, the new capacity is 1700 (not 2000).
    pub fn set_limit(&mut self, new_limit: u64, env: &Env, duration: u64) {
        let now = env.ledger().timestamp();
        let current = self.capacity_at(env, duration);
        let old_limit = self.limit;

        self.current_capacity = if new_limit < old_limit {
            current.saturating_sub(old_limit - new_limit)
        } else {
            current.saturating_add(new_limit - old_limit).min(new_limit)
        };

        self.limit = new_limit;
        self.last_tx_timestamp = now;
    }
}

/// Read-only view of the rate limiter state exposed by the NTT Manager.
///
/// Surfaces outbound/inbound capacity and queued-transfer entries so
/// off-chain systems can observe rate-limit behavior without driving the
/// transfer flow itself.
///
/// The `#[contractclient]` attribute generates a `RateLimiterClient`
/// binding for callers that need to drive these queries.
#[contractclient(name = "RateLimiterClient")]
pub trait RateLimiterInterface {
    /// Returns the outbound rate limit in token units.
    fn get_outbound_limit(env: Env) -> Result<i128, NttManagerError>;
    /// Returns the current outbound capacity in token units, after time-based refill.
    fn get_outbound_capacity(env: Env) -> Result<i128, NttManagerError>;
    /// Returns the current inbound capacity for `chain_id` in token units, if
    /// that peer exists.
    fn get_inbound_capacity(env: Env, chain_id: u32) -> Result<Option<i128>, NttManagerError>;
    /// Returns the inbound rate limit for `chain_id` in token units, if that
    /// peer exists.
    fn get_inbound_limit(env: Env, chain_id: u32) -> Result<Option<i128>, NttManagerError>;
    /// Returns `sender`'s queued outbound transfer under `id`, if present.
    fn get_outbound_queue_item(
        env: Env,
        sender: Address,
        id: u64,
    ) -> Option<OutboundQueuedTransfer>;
    /// Returns the queue id `sender`'s next queued outbound transfer takes.
    /// Ids start at 0 and only `sender`'s own queued transfers advance them.
    fn get_outbound_queue_nonce(env: Env, sender: Address) -> u64;
    /// Returns the queued inbound transfer for `digest`, if present.
    fn get_inbound_queue_item(env: Env, digest: BytesN<32>) -> Option<InboundQueuedTransfer>;
}
