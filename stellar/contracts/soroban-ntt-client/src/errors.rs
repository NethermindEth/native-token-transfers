//! Contract error vocabularies returned across the NTT manager and transceiver.
//!
//! Discriminants are part of the on-chain ABI: appending variants is safe,
//! reordering or reusing retired numbers is not.

use soroban_sdk::contracterror;
use wormhole_soroban_client::WormholeError;

/// Errors returned by the NTT Manager contract.
///
/// Variants are grouped by numeric range so clients can classify failures
/// without string matching:
/// - `1..=9`: message encoding, decoding, amount normalization, and chain-id validation
/// - `13`: pauser dispatch
/// - `20`, `30`: uninitialized storage or components
/// - `40..=49`: transceiver registry, threshold management, and transceiver-call failures
/// - `50..=55`: peer registration and validation
/// - `60..=68`: outbound/inbound transfer flow
/// - `80..=84`: attestation processing and redemption
/// - `85`: ownership cannot be renounced
///
/// Owner auth failures surface as OZ `OwnableError` (2100..=2102) and
/// `RoleTransferError` (2200..=2203). Pause failures surface as
/// `PausableError::EnforcedPause = 1000`, or `ExpectedPause = 1001` from
/// `set_token_admin`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[contracterror]
#[repr(u32)]
pub enum NttManagerError {
    /// Payload is shorter than the minimum NTT message length.
    MessageTooShort = 1,
    /// NTT message prefix does not match the expected magic bytes.
    InvalidPrefix = 2,
    /// Decimals are out of range: local token at most 255, wire at most 8.
    InvalidDecimals = 3,
    /// Chain identifier exceeds `u16::MAX`, which Wormhole chain IDs must fit in.
    ChainIdTooLarge = 4,
    /// Additional transfer payload exceeds the maximum encodable length.
    PayloadTooLong = 5,
    /// Reserved: not returned, kept so that code 6 is never reassigned.
    DecimalMismatch = 6,
    /// Arithmetic overflow while normalizing or summing a transfer amount.
    AmountOverflow = 7,
    /// Manager's own chain ID cannot be zero.
    InvalidChainIdZero = 8,
    /// Bytes remain after a decoded NTT message.
    InvalidMessageLength = 9,
    /// Caller is neither the contract owner nor the designated pauser.
    NotAdminOrPauser = 13,
    /// Rate-limit duration cannot be zero.
    RateLimitNotInitialized = 20,
    /// Required contract state has not been initialized.
    NotInitialized = 30,
    /// The address provided is not a registered transceiver.
    TransceiverNotRegistered = 40,
    /// The transceiver registry is full (bitmap capacity, 64 entries).
    MaxTransceiversReached = 41,
    /// Attestation threshold is zero while one or more transceivers are registered.
    ZeroThreshold = 42,
    /// Attestation threshold exceeds the number of enabled transceivers.
    ThresholdTooHigh = 43,
    /// The transceiver is already enabled.
    TransceiverAlreadyEnabled = 44,
    /// The transceiver is already disabled.
    TransceiverAlreadyDisabled = 45,
    /// Cannot disable the only remaining enabled transceiver.
    CannotDisableLastTransceiver = 46,
    /// There are no enabled transceivers to send through.
    NoEnabledTransceivers = 47,
    /// Transceiver bitmap index is outside the representable range.
    BitmapIndexOutOfRange = 48,
    /// A call to a registered transceiver failed (e.g. `quote_delivery_price` or `send_message`).
    TransceiverCallFailed = 49,
    /// No peer is registered for the given chain ID.
    PeerNotFound = 50,
    /// Peer chain ID cannot be zero.
    InvalidPeerChainIdZero = 51,
    /// Peer chain ID equals this manager's own chain ID.
    InvalidPeerSameChainId = 52,
    /// Peer address is the zero address.
    InvalidPeerZeroAddress = 53,
    /// Peer token decimals are outside the valid range.
    InvalidPeerDecimals = 54,
    /// Peer parameters failed generic validation.
    InvalidPeer = 55,
    /// Transfer amount is zero after normalization.
    ZeroAmount = 60,
    /// Recipient address is invalid (e.g. zero address).
    InvalidRecipient = 61,
    /// Transfer would exceed the configured rate limit and `should_queue` was false.
    TransferExceedsRateLimit = 62,
    /// No transfer is queued under the given key.
    TransferNotQueued = 63,
    /// Queued inbound transfer is not yet eligible for release.
    TransferNotReleasable = 64,
    /// Not returned: the outbound queue is keyed by sender, so a canceller
    /// reaches only its own entries and gets `TransferNotQueued` otherwise.
    CancellerNotSender = 65,
    /// Inbound recipient has not registered its address on the Wormhole core
    /// registry, so the hashed `to` cannot be resolved. Retryable: register and redeem again.
    RecipientNotRegistered = 66,
    /// Resolving the inbound recipient through the Wormhole core registry failed:
    /// the core is unreachable, misconfigured, or returned an unexpected error.
    WormholeCoreCallFailed = 67,
    /// Locking custody credited the manager a different amount than was
    /// transferred, as a fee-on-transfer token does.
    BadAmountAfterTransfer = 68,
    /// Attestation received from a transceiver that is not enabled.
    TransceiverNotEnabled = 80,
    /// This transceiver has already attested to the given message.
    TransceiverAlreadyAttested = 81,
    /// The inbound transfer has already been redeemed.
    TransferAlreadyRedeemed = 82,
    /// Message target chain does not match this manager's chain ID.
    InvalidTargetChain = 83,
    /// Transfer has not reached the attestation threshold yet.
    TransferNotApproved = 84,
    /// Ownership cannot be renounced; it can only be transferred.
    CannotRenounceOwnership = 85,
    /// A rate limit is negative, or does not fit a `u64` once trimmed to
    /// `min(8, token decimals)`.
    InvalidLimit = 86,
}

/// Errors returned by the Wormhole Transceiver contract.
///
/// Variants are grouped by numeric range:
/// - `1`: required state not initialized
/// - `10..=15`: peer registration and chain ID validation
/// - `20..=23`: Wormhole core interactions and manager queries
/// - `30..=37`: NTT message decoding and attestation dispatch
///
/// Owner auth failures surface as OZ `OwnableError::OwnerNotSet` (2100) when
/// the manager has no owner.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[contracterror]
#[repr(u32)]
pub enum TransceiverError {
    /// Required contract state has not been initialized.
    NotInitialized = 1,
    /// Peer chain ID cannot be zero.
    InvalidPeerChainIdZero = 10,
    /// Peer emitter address is the zero address.
    InvalidPeerZeroAddress = 11,
    /// A peer is already registered for the given chain ID. Peer registration
    /// is one-shot — redeploy the transceiver to correct a mistake.
    PeerAlreadySet = 12,
    /// No peer is registered for the given chain ID.
    PeerNotFound = 13,
    /// The peer for this chain is registered but currently disabled.
    PeerDisabled = 14,
    /// Chain ID exceeds `u16::MAX` (the Wormhole chain ID range).
    ChainIdTooLarge = 15,
    /// Wormhole core rejected the VAA — invalid format, signatures, or guardian set.
    WormholeVerificationFailed = 20,
    /// Wormhole core read query (e.g. `get_message_fee`) failed at the host level.
    WormholeQueryFailed = 21,
    /// Wormhole core rejected the outbound `post_message` call.
    WormholePostFailed = 22,
    /// A query to the owning NTT manager (mode, token, decimals) failed.
    ManagerQueryFailed = 23,
    /// Decoded NTT message prefix did not match the Wormhole transceiver magic bytes.
    InvalidTransceiverPrefix = 30,
    /// NTT message payload is shorter than the minimum transceiver message length.
    MessageTooShort = 31,
    /// Outbound manager payload exceeds the maximum encodable length (`u16::MAX`).
    PayloadTooLong = 32,
    /// Recipient manager ID in the decoded message does not match this transceiver's manager.
    UnexpectedRecipientManager = 33,
    /// A VAA with the same `(emitter_chain, emitter_address, sequence)` has already been consumed.
    ReplayDetected = 34,
    /// VAA emitter address does not match the registered peer emitter for its chain.
    UnexpectedEmitter = 35,
    /// The downstream manager rejected the forwarded attestation.
    ManagerRejectedMessage = 36,
    /// Bytes remain after a decoded transceiver message.
    InvalidMessageLength = 37,
}

// Maps `BytesReader` truncation errors so message decoders can `?`-propagate.
impl From<WormholeError> for NttManagerError {
    fn from(_: WormholeError) -> Self {
        NttManagerError::MessageTooShort
    }
}

impl From<WormholeError> for TransceiverError {
    fn from(_: WormholeError) -> Self {
        TransceiverError::MessageTooShort
    }
}
