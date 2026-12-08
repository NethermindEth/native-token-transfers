pub use soroban_ntt_client::{
    AttestationInfo, AttestationResult, InboundQueuedTransfer, Mode, NttManagerPeer,
    OutboundQueuedTransfer, TransferResult,
};
use soroban_sdk::{contracttype, Address, BytesN};

/// Storage keys for contract state.
///
/// Keys are organized by storage type:
/// - Simple keys: Stored in instance storage (config, counters)
/// - Parameterized keys: Stored in persistent storage (peers, attestations, queues)
#[derive(Clone)]
#[contracttype]
pub enum DataKey {
    // Instance storage - core configuration
    /// Separate pauser role for emergency pause operations.
    Pauser,
    Token,
    Mode,
    ChainId,
    /// Minimum number of transceiver attestations required to execute a transfer.
    Threshold,
    /// Monotonically increasing sequence number for outbound messages.
    NextSequence,
    Version,
    TransceiverCount,
    /// Bitmap of enabled transceivers (bit N = transceiver index N is enabled).
    EnabledBitmap,
    OutboundRateLimit,
    /// Rate limit refill duration in seconds.
    RateLimitDuration,
    /// Wormhole core contract, queried to resolve inbound recipient addresses.
    WormholeCore,

    // Persistent storage - per-chain/message data
    /// Peer NTT Manager address for a given chain ID.
    Peer(u32),
    /// Transceiver contract address by index.
    Transceiver(u32),
    /// Reverse lookup: transceiver address to index.
    TransceiverIndex(Address),
    /// Attestation bitmap for a message digest.
    Attestation(BytesN<32>),
    /// Queued outbound transfer by sender and that sender's queue id.
    OutboundQueueBySender(Address, u64),
    /// Queue id the sender's next queued outbound transfer takes.
    OutboundQueueNonce(Address),
    /// Queued inbound transfer by message digest.
    InboundQueue(BytesN<32>),
}
