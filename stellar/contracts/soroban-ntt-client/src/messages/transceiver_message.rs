use soroban_sdk::{contracttype, Bytes, BytesN, Env};
use wormhole_soroban_client::BytesReader;

use crate::constants::{BROADCAST_ID_PREFIX, BROADCAST_PEER_PREFIX, WH_TRANSCEIVER_PREFIX};
use crate::errors::TransceiverError;
use crate::types::Mode;

/// Wormhole transceiver envelope wrapping a manager payload.
///
/// Receivers verify the envelope, route the inner `manager_payload` to their
/// local NTT manager, and protect against replay using `(emitter_chain,
/// emitter_address, sequence)` from the carrying VAA.
///
/// # Wire Format
/// - `[4]`  prefix: [`WH_TRANSCEIVER_PREFIX`]
/// - `[32]` source_manager
/// - `[32]` recipient_manager
/// - `[2]`  manager_payload_len (big-endian)
/// - `[var]` manager_payload
/// - `[2]`  transceiver_payload_len (big-endian)
/// - `[var]` transceiver_payload
///
/// `transceiver_payload` is reserved by the cross-chain protocol for
/// transceiver-private metadata (see EVM `TransceiverStructs.sol`,
/// Solana `ntt-messages::transceiver`, Sui `ntt_common::transceiver_message`).
/// The Wormhole transceiver in this workspace does not populate it today,
/// but the field is part of the wire format and is preserved on
/// encode/decode to stay byte-compatible with peer chains.
#[derive(Clone, Debug, PartialEq, Eq)]
#[contracttype]
pub struct TransceiverMessage {
    /// Manager that produced the underlying NTT message.
    pub source_manager: BytesN<32>,
    /// Manager expected to consume `manager_payload`.
    pub recipient_manager: BytesN<32>,
    /// Opaque payload destined for the recipient manager.
    pub manager_payload: Bytes,
    /// Optional transceiver-private payload (currently always empty for the
    /// Wormhole transceiver). Preserved across encode/decode for cross-chain
    /// wire compatibility.
    pub transceiver_payload: Bytes,
}

impl TransceiverMessage {
    /// Minimum encoded size: prefix + two managers + two length prefixes.
    pub const MIN_SIZE: u32 = 4 + 32 + 32 + 2 + 2;

    /// Serializes to the cross-chain wire format.
    ///
    /// Returns `PayloadTooLong` if either `manager_payload` or
    /// `transceiver_payload` exceeds `u16::MAX`.
    pub fn to_bytes(&self, env: &Env) -> Result<Bytes, TransceiverError> {
        if self.manager_payload.len() > u16::MAX as u32
            || self.transceiver_payload.len() > u16::MAX as u32
        {
            return Err(TransceiverError::PayloadTooLong);
        }

        let mut buf = Bytes::from_array(env, &WH_TRANSCEIVER_PREFIX);
        buf.extend_from_array(&self.source_manager.to_array());
        buf.extend_from_array(&self.recipient_manager.to_array());

        buf.extend_from_array(&(self.manager_payload.len() as u16).to_be_bytes());
        buf.append(&self.manager_payload);

        buf.extend_from_array(&(self.transceiver_payload.len() as u16).to_be_bytes());
        buf.append(&self.transceiver_payload);

        Ok(buf)
    }

    /// Deserializes from the cross-chain wire format.
    ///
    /// Returns `MessageTooShort` if the input is truncated,
    /// `InvalidTransceiverPrefix` if the magic bytes don't match, or
    /// `InvalidMessageLength` if bytes remain after the message.
    pub fn from_bytes(_env: &Env, bytes: &Bytes) -> Result<Self, TransceiverError> {
        if bytes.len() < Self::MIN_SIZE {
            return Err(TransceiverError::MessageTooShort);
        }

        let mut reader = BytesReader::new(bytes);

        if reader.read_u32_be()? != u32::from_be_bytes(WH_TRANSCEIVER_PREFIX) {
            return Err(TransceiverError::InvalidTransceiverPrefix);
        }

        let source_manager: BytesN<32> = reader.read_bytes_n()?;
        let recipient_manager: BytesN<32> = reader.read_bytes_n()?;

        let manager_payload_len = reader.read_u16_be()? as u32;
        let manager_payload = reader.read_bytes(manager_payload_len)?;

        let transceiver_payload_len = reader.read_u16_be()? as u32;
        let transceiver_payload = reader.read_bytes(transceiver_payload_len)?;

        if reader.remaining() != 0 {
            return Err(TransceiverError::InvalidMessageLength);
        }

        Ok(Self {
            source_manager,
            recipient_manager,
            manager_payload,
            transceiver_payload,
        })
    }
}

/// Broadcast payload announcing this transceiver to the NTT Accountant.
///
/// # Wire Format (70 bytes)
/// - `[4]`  prefix: [`BROADCAST_ID_PREFIX`]
/// - `[32]` manager_address
/// - `[1]`  manager_mode  (0 = Locking, 1 = Burning)
/// - `[32]` token_address
/// - `[1]`  token_decimals
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WormholeTransceiverInfo {
    pub manager_address: BytesN<32>,
    pub manager_mode: Mode,
    pub token_address: BytesN<32>,
    pub token_decimals: u8,
}

impl WormholeTransceiverInfo {
    /// Encoded payload size in bytes.
    pub const SIZE: u32 = 4 + 32 + 1 + 32 + 1;

    /// Serializes to the cross-chain wire format.
    pub fn to_bytes(&self, env: &Env) -> Bytes {
        let mut buf = Bytes::from_array(env, &BROADCAST_ID_PREFIX);
        buf.extend_from_array(&self.manager_address.to_array());
        buf.extend_from_array(&[self.manager_mode as u8]);
        buf.extend_from_array(&self.token_address.to_array());
        buf.extend_from_array(&[self.token_decimals]);
        buf
    }
}

/// Broadcast payload announcing a peer transceiver registration to the
/// NTT Accountant.
///
/// # Wire Format (38 bytes)
/// - `[4]`  prefix: [`BROADCAST_PEER_PREFIX`]
/// - `[2]`  chain_id (big-endian)
/// - `[32]` transceiver_address
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WormholeTransceiverRegistration {
    pub chain_id: u16,
    pub transceiver_address: BytesN<32>,
}

impl WormholeTransceiverRegistration {
    /// Encoded payload size in bytes.
    pub const SIZE: u32 = 4 + 2 + 32;

    /// Serializes to the cross-chain wire format.
    pub fn to_bytes(&self, env: &Env) -> Bytes {
        let mut buf = Bytes::from_array(env, &BROADCAST_PEER_PREFIX);
        buf.extend_from_array(&self.chain_id.to_be_bytes());
        buf.extend_from_array(&self.transceiver_address.to_array());
        buf
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transceiver_message_rejects_trailing_bytes() {
        let env = Env::default();
        let mut bytes = TransceiverMessage {
            source_manager: BytesN::from_array(&env, &[1; 32]),
            recipient_manager: BytesN::from_array(&env, &[2; 32]),
            manager_payload: Bytes::from_array(&env, &[3]),
            transceiver_payload: Bytes::new(&env),
        }
        .to_bytes(&env)
        .unwrap();
        bytes.push_back(0xff);

        assert_eq!(
            TransceiverMessage::from_bytes(&env, &bytes).err(),
            Some(TransceiverError::InvalidMessageLength)
        );
    }
}
