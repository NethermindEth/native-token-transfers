//! Outbound transfer operations and queue management.
//!
//! This module handles the complete lifecycle of outbound cross-chain transfers:
//! - Immediate transfers that pass rate limiting
//! - Queued transfers that exceed rate limits
//! - Queue completion and cancellation

use soroban_ntt_client::{
    emit_outbound_transfer_cancelled, emit_outbound_transfer_queued,
    emit_outbound_transfer_rate_limited, emit_transfer_sent, flatten_call, is_zero_bytes32,
    native_token, sequence_to_message_id, NativeTokenTransfer, NttManagerError, NttManagerMessage,
    TransceiverClient, TrimmedAmount,
};
use soroban_sdk::{token, Address, Bytes, BytesN, Env};
use wormhole_soroban_client::hash_address;

use crate::{
    peers::{get_peer, refill_inbound},
    rate_limit::{consume_or_delay_outbound, RateLimitResult},
    state::{OutboundQueuedTransfer, TransferResult},
    storage::{InstanceStorage, OutboundQueueEntry, OutboundQueueNonceEntry},
    token_ops::{custody_tokens, get_token_decimals, release_tokens},
    transceivers::{get_enabled_bitmap, get_enabled_transceivers},
};

/// The message-shaping parameters for an outbound transfer, bundled so
/// [`send_transfer`] takes one cohesive argument rather than a long list.
struct OutboundMessage {
    amount: TrimmedAmount,
    recipient_chain: u32,
    recipient_ntt_manager: BytesN<32>,
    recipient: BytesN<32>,
    source_token: BytesN<32>,
    additional_payload: Option<Bytes>,
}

/// Sends a transfer message to all enabled transceivers.
///
/// Creates an NTT message with id `sequence`, computes its digest, and
/// dispatches it to each enabled transceiver for cross-chain delivery. Returns
/// the digest for tracking and verification.
/// `payer` pays each transceiver its delivery quote in XLM before dispatch.
fn send_transfer(
    env: &Env,
    sender: &Address,
    payer: &Address,
    sequence: u64,
    msg: &OutboundMessage,
) -> Result<BytesN<32>, NttManagerError> {
    let storage = InstanceStorage::new(env);
    let message_id = sequence_to_message_id(env, sequence);
    let sender_bytes = hash_address(env, sender);

    let ntt_message = NttManagerMessage {
        id: message_id,
        sender: sender_bytes,
        payload: NativeTokenTransfer {
            amount: msg.amount,
            source_token: msg.source_token.clone(),
            to: msg.recipient.clone(),
            to_chain: msg.recipient_chain,
            additional_payload: msg.additional_payload.clone(),
        },
    };

    let our_chain_id = storage.chain_id()?;

    let digest = ntt_message.compute_digest(env, our_chain_id as u16)?;
    let payload = ntt_message.to_bytes(env)?;

    let transceivers = get_enabled_transceivers(env)?;
    if transceivers.is_empty() {
        return Err(NttManagerError::NoEnabledTransceivers);
    }

    let xlm = token::Client::new(env, &native_token(env));
    let mut total_fee = 0;
    for transceiver in transceivers.iter() {
        let client = TransceiverClient::new(env, &transceiver);
        let fee = flatten_call(
            client.try_quote_delivery_price(&msg.recipient_chain),
            NttManagerError::TransceiverCallFailed,
        )?;
        if fee > 0 {
            xlm.transfer(payer, &transceiver, &fee);
            total_fee += fee;
        }
        flatten_call(
            client.try_send_message(&msg.recipient_chain, &msg.recipient_ntt_manager, &payload),
            NttManagerError::TransceiverCallFailed,
        )?;
    }

    emit_transfer_sent(
        env,
        &msg.recipient,
        msg.amount.untrim(get_token_decimals(env)?) as i128,
        total_fee,
        msg.recipient_chain,
        sequence,
        &digest,
    );

    Ok(digest)
}

/// Core transfer logic with rate limiting and queuing support.
///
/// Validates the transfer amount and recipient, normalizes decimals, and takes
/// custody of tokens. Checks the rate limiter and either sends immediately or
/// queues the transfer based on `should_queue`. If queueing is disabled and the
/// rate limit is exceeded, fails with `TransferExceedsRateLimit` and the host rolls
/// back custody.
///
/// A queued transfer is stored under the sender and the sender's next queue id,
/// so no other sender's transfer can change the key a simulation declared.
///
/// # Errors
/// - `ZeroAmount` if amount is zero or negative, or trims to zero
/// - `InvalidRecipient` if recipient is all zeros
/// - `PeerNotFound` if no peer registered for recipient chain
/// - `NoEnabledTransceivers` if no transceivers are enabled
/// - `BadAmountAfterTransfer` if locking custody is credited other than exactly the amount
/// - `TransferExceedsRateLimit` if rate limited and `should_queue` is false
pub fn transfer_internal(
    env: &Env,
    sender: &Address,
    amount: i128,
    recipient_chain: u32,
    recipient: &BytesN<32>,
    should_queue: bool,
    additional_payload: Option<Bytes>,
) -> Result<TransferResult, NttManagerError> {
    if amount <= 0 {
        return Err(NttManagerError::ZeroAmount);
    }

    if is_zero_bytes32(recipient) {
        return Err(NttManagerError::InvalidRecipient);
    }

    let peer = get_peer(env, recipient_chain).ok_or(NttManagerError::PeerNotFound)?;

    if get_enabled_bitmap(env).is_empty() {
        return Err(NttManagerError::NoEnabledTransceivers);
    }

    let storage = InstanceStorage::new(env);
    let token = storage.token()?;
    let our_decimals = get_token_decimals(env)?;

    let mut transfer_amount = amount as u128;
    let trimmed = TrimmedAmount::remove_dust(
        &mut transfer_amount,
        our_decimals,
        peer.token_decimals as u8,
    )?;
    if trimmed.is_zero() {
        return Err(NttManagerError::ZeroAmount);
    }
    let rate_amount = trimmed.shift(our_decimals)?;

    custody_tokens(env, sender, transfer_amount as i128)?;

    let rate_result = consume_or_delay_outbound(env, rate_amount);

    let source_token = hash_address(env, &token);
    let sequence = storage.use_sequence();

    match rate_result {
        RateLimitResult::Consumed => {
            let message = OutboundMessage {
                amount: trimmed,
                recipient_chain,
                recipient_ntt_manager: peer.address.clone(),
                recipient: recipient.clone(),
                source_token: source_token.clone(),
                additional_payload: additional_payload.clone(),
            };
            let digest = send_transfer(env, sender, sender, sequence, &message)?;

            refill_inbound(env, recipient_chain, rate_amount);

            Ok(TransferResult::immediate(sequence, digest))
        }
        RateLimitResult::Delayed(release_timestamp) => {
            if !should_queue {
                return Err(NttManagerError::TransferExceedsRateLimit);
            }

            let current_capacity = storage
                .outbound_rate_limit()
                .capacity_at(env, storage.rate_limit_duration());
            let capacity = TrimmedAmount::new(
                current_capacity,
                TrimmedAmount::MAX_DECIMALS.min(our_decimals),
            )?;
            emit_outbound_transfer_rate_limited(
                env,
                sender,
                sequence,
                transfer_amount as i128,
                capacity.untrim(our_decimals) as i128,
            );

            let queued = OutboundQueuedTransfer {
                sender: sender.clone(),
                sequence,
                amount: trimmed,
                recipient_chain,
                recipient_ntt_manager: peer.address.clone(),
                recipient: recipient.clone(),
                source_token: source_token.clone(),
                release_timestamp,
                additional_payload: additional_payload.clone(),
            };

            let nonce = OutboundQueueNonceEntry::new(env, sender);
            let id = nonce.get_or_default();
            nonce.set(&(id + 1));
            OutboundQueueEntry::new(env, sender, id).set(&queued);
            emit_outbound_transfer_queued(env, sequence, sender, id);

            let message_id = sequence_to_message_id(env, sequence);
            let sender_bytes = hash_address(env, sender);
            let ntt_message = NttManagerMessage {
                id: message_id,
                sender: sender_bytes,
                payload: NativeTokenTransfer {
                    amount: trimmed,
                    source_token,
                    to: recipient.clone(),
                    to_chain: recipient_chain,
                    additional_payload,
                },
            };
            let our_chain_id = storage.chain_id()?;
            let digest = ntt_message.compute_digest(env, our_chain_id as u16)?;

            Ok(TransferResult::queued(sequence, id, digest))
        }
    }
}

/// Completes a queued outbound transfer after its release timestamp.
///
/// Anyone can call this once `release_timestamp` is reached. Removes the transfer
/// from the queue and sends the message to transceivers. The rate limit check is
/// skipped because the delay period has already been served.
///
/// The message is sent under the queue sequence, so its sequence and digest
/// match those returned when the transfer was queued.
///
/// # Errors
/// - `TransferNotQueued` if `sender` has no transfer queued under `id`
/// - `TransferNotReleasable` if current time is before release timestamp
pub fn complete_outbound_queued_transfer(
    env: &Env,
    payer: &Address,
    sender: &Address,
    id: u64,
) -> Result<TransferResult, NttManagerError> {
    let entry = OutboundQueueEntry::new(env, sender, id);
    let queued = entry.get_or_err()?;

    let now = env.ledger().timestamp();
    if now < queued.release_timestamp {
        return Err(NttManagerError::TransferNotReleasable);
    }

    entry.remove();

    // Rate limit check is intentionally skipped here.
    // The user already served their delay in the queue, so we proceed directly.
    // This matches EVM behavior in NttManager.sol:completeOutboundQueuedTransfer

    let message = OutboundMessage {
        amount: queued.amount,
        recipient_chain: queued.recipient_chain,
        recipient_ntt_manager: queued.recipient_ntt_manager.clone(),
        recipient: queued.recipient.clone(),
        source_token: queued.source_token.clone(),
        additional_payload: queued.additional_payload.clone(),
    };
    let digest = send_transfer(env, sender, payer, queued.sequence, &message)?;

    Ok(TransferResult::immediate(queued.sequence, digest))
}

/// Cancels a queued outbound transfer and refunds tokens to the sender.
///
/// The queue is keyed by sender, so only the original sender reaches their
/// queued transfer. Removes the transfer from persistent storage and releases the
/// tokens back to the sender. The refund amount is calculated by expanding the
/// trimmed amount back to the token's decimals.
///
/// # Errors
/// - `TransferNotQueued` if `sender` has no transfer queued under `id`
pub fn cancel_outbound_queued_transfer(
    env: &Env,
    sender: &Address,
    id: u64,
) -> Result<(), NttManagerError> {
    let entry = OutboundQueueEntry::new(env, sender, id);
    let queued = entry.get_or_err()?;

    entry.remove();

    let token_decimals = get_token_decimals(env)?;
    let refund_amount = queued.amount.untrim(token_decimals) as i128;

    release_tokens(env, sender, refund_amount)?;
    emit_outbound_transfer_cancelled(env, queued.sequence, sender, refund_amount);

    Ok(())
}
