use soroban_sdk::{contracttype, Bytes, BytesN, Env};
use wormhole_soroban_client::BytesReader;

use crate::constants::NTT_PREFIX;
use crate::errors::NttManagerError;
use crate::messages::TrimmedAmount;
use crate::utils::validate_chain_id;

/// Core payload for cross-chain token transfers.
///
/// Inner payload of [`NttManagerMessage`]. Carries transfer amount, source
/// token, recipient, and destination chain.
///
/// # Wire Format (79+ bytes)
/// - `[4]` prefix: [`NTT_PREFIX`]
/// - `[1]` decimals
/// - `[8]` amount (big-endian)
/// - `[32]` source_token
/// - `[32]` to (recipient)
/// - `[2]` to_chain (big-endian)
/// - `[2]` additional_payload_len (optional)
/// - `[var]` additional_payload (optional)
#[derive(Clone, Debug, PartialEq, Eq)]
#[contracttype]
pub struct NativeTokenTransfer {
    pub amount: TrimmedAmount,
    /// Source token address, left-padded to 32 bytes.
    pub source_token: BytesN<32>,
    /// Recipient address on the destination chain.
    pub to: BytesN<32>,
    /// Destination Wormhole chain ID. Stored as `u32` for Soroban
    /// compatibility, serialized as `u16`.
    pub to_chain: u32,
    /// Optional payload for custom integrations. An empty payload encodes the
    /// same as `None`, as on EVM.
    pub additional_payload: Option<Bytes>,
}

impl NativeTokenTransfer {
    /// Minimum message size without additional payload.
    pub const MIN_SIZE: u32 = 4 + 1 + 8 + 32 + 32 + 2;

    /// Serializes to the cross-chain wire format.
    ///
    /// Returns `ChainIdTooLarge` if `to_chain` exceeds `u16::MAX`,
    /// or `PayloadTooLong` if additional payload exceeds 65535 bytes.
    pub fn to_bytes(&self, env: &Env) -> Result<Bytes, NttManagerError> {
        let to_chain = validate_chain_id(self.to_chain).ok_or(NttManagerError::ChainIdTooLarge)?;

        let mut buf = Bytes::from_array(env, &NTT_PREFIX);
        buf.append(&self.amount.to_bytes(env));
        buf.extend_from_array(&self.source_token.to_array());
        buf.extend_from_array(&self.to.to_array());
        buf.extend_from_array(&to_chain.to_be_bytes());

        if let Some(payload) = self.additional_payload.as_ref().filter(|p| !p.is_empty()) {
            if payload.len() > u16::MAX as u32 {
                return Err(NttManagerError::PayloadTooLong);
            }
            let len = payload.len() as u16;
            buf.extend_from_array(&len.to_be_bytes());
            buf.append(payload);
        }

        Ok(buf)
    }

    /// Deserializes from the cross-chain wire format using `BytesReader`.
    ///
    /// Returns `MessageTooShort` if the input is truncated, `InvalidPrefix`
    /// if the magic bytes don't match, or `InvalidMessageLength` if bytes
    /// remain after the transfer.
    pub fn from_bytes(_env: &Env, bytes: &Bytes) -> Result<Self, NttManagerError> {
        if bytes.len() < Self::MIN_SIZE {
            return Err(NttManagerError::MessageTooShort);
        }

        let mut reader = BytesReader::new(bytes);

        if reader.read_u32_be()? != u32::from_be_bytes(NTT_PREFIX) {
            return Err(NttManagerError::InvalidPrefix);
        }

        let decimals = reader.read_u8()?;
        let amount_val = reader.read_u64_be()?;
        let amount = TrimmedAmount::new(amount_val, decimals)?;

        let source_token: BytesN<32> = reader.read_bytes_n()?;
        let to: BytesN<32> = reader.read_bytes_n()?;
        let to_chain = reader.read_u16_be()? as u32;

        let additional_payload = if reader.remaining() > 0 {
            let len = reader.read_u16_be()? as u32;
            Some(reader.read_bytes(len)?)
        } else {
            None
        };

        if reader.remaining() != 0 {
            return Err(NttManagerError::InvalidMessageLength);
        }

        Ok(Self {
            amount,
            source_token,
            to,
            to_chain,
            additional_payload,
        })
    }
}

/// Wrapper message that includes sender information and a unique ID.
///
/// Wraps [`NativeTokenTransfer`] with metadata required for message tracking
/// and attestation across chains.
///
/// # Wire Format (66+ bytes)
/// - `[32]` id (unique message identifier)
/// - `[32]` sender (original sender, left-padded)
/// - `[2]` payload_len (big-endian)
/// - `[var]` payload (encoded `NativeTokenTransfer`)
#[derive(Clone, Debug, PartialEq, Eq)]
#[contracttype]
pub struct NttManagerMessage {
    /// Unique message identifier, typically derived from sequence number.
    pub id: BytesN<32>,
    /// Original sender address, left-padded to 32 bytes.
    pub sender: BytesN<32>,
    /// The transfer payload.
    pub payload: NativeTokenTransfer,
}

impl NttManagerMessage {
    /// Minimum message size: 32 (id) + 32 (sender) + 2 (len).
    pub const MIN_SIZE: u32 = 32 + 32 + 2;

    /// Serializes to the cross-chain wire format.
    ///
    /// Returns `PayloadTooLong` if the encoded transfer exceeds 65535 bytes,
    /// or propagates errors from [`NativeTokenTransfer::to_bytes`].
    pub fn to_bytes(&self, env: &Env) -> Result<Bytes, NttManagerError> {
        let mut buf = Bytes::from_array(env, &self.id.to_array());
        buf.extend_from_array(&self.sender.to_array());

        let payload_bytes = self.payload.to_bytes(env)?;
        let payload_len =
            u16::try_from(payload_bytes.len()).map_err(|_| NttManagerError::PayloadTooLong)?;
        buf.extend_from_array(&payload_len.to_be_bytes());
        buf.append(&payload_bytes);

        Ok(buf)
    }

    /// Deserializes from the cross-chain wire format.
    ///
    /// Returns `MessageTooShort` if the input is truncated,
    /// `InvalidMessageLength` if bytes remain after the payload, or propagates
    /// errors from [`NativeTokenTransfer::from_bytes`].
    pub fn from_bytes(env: &Env, bytes: &Bytes) -> Result<Self, NttManagerError> {
        if bytes.len() < Self::MIN_SIZE {
            return Err(NttManagerError::MessageTooShort);
        }

        let mut reader = BytesReader::new(bytes);

        let id: BytesN<32> = reader.read_bytes_n()?;
        let sender: BytesN<32> = reader.read_bytes_n()?;
        let payload_len = reader.read_u16_be()? as u32;
        let payload_bytes = reader.read_bytes(payload_len)?;
        let payload = NativeTokenTransfer::from_bytes(env, &payload_bytes)?;

        if reader.remaining() != 0 {
            return Err(NttManagerError::InvalidMessageLength);
        }

        Ok(Self {
            id,
            sender,
            payload,
        })
    }

    /// Computes the message digest for attestation tracking.
    ///
    /// Propagates errors from [`Self::to_bytes`].
    pub fn compute_digest(
        &self,
        env: &Env,
        source_chain: u16,
    ) -> Result<BytesN<32>, NttManagerError> {
        let mut data = Bytes::from_array(env, &source_chain.to_be_bytes());
        data.append(&self.to_bytes(env)?);
        Ok(env.crypto().keccak256(&data).into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(env: &Env, additional_payload: Bytes) -> NttManagerMessage {
        NttManagerMessage {
            id: BytesN::from_array(env, &[1; 32]),
            sender: BytesN::from_array(env, &[2; 32]),
            payload: NativeTokenTransfer {
                amount: TrimmedAmount::new(1, 8).unwrap(),
                source_token: BytesN::from_array(env, &[3; 32]),
                to: BytesN::from_array(env, &[4; 32]),
                to_chain: 1,
                additional_payload: Some(additional_payload),
            },
        }
    }

    // The transfer encodes to 81 bytes plus the additional payload, so 65_454
    // additional bytes is the most the `u16` length can frame.
    #[test]
    fn ntt_manager_message_rejects_oversized_payload() {
        let env = Env::default();
        let payload = Bytes::from_slice(&env, &[0; 65_455]);

        assert!(message(&env, payload.slice(1..)).to_bytes(&env).is_ok());
        assert_eq!(
            message(&env, payload).to_bytes(&env).err(),
            Some(NttManagerError::PayloadTooLong)
        );
    }

    // Without a payload a trailing byte is read as a truncated length, so the
    // transfer carries one to reach the end-of-message check.
    #[test]
    fn native_token_transfer_rejects_trailing_bytes() {
        let env = Env::default();
        let mut bytes = message(&env, Bytes::from_array(&env, &[5]))
            .payload
            .to_bytes(&env)
            .unwrap();
        bytes.push_back(0xff);

        assert_eq!(
            NativeTokenTransfer::from_bytes(&env, &bytes).err(),
            Some(NttManagerError::InvalidMessageLength)
        );
    }

    #[test]
    fn ntt_manager_message_rejects_trailing_bytes() {
        let env = Env::default();
        let mut bytes = message(&env, Bytes::new(&env)).to_bytes(&env).unwrap();
        bytes.push_back(0xff);

        assert_eq!(
            NttManagerMessage::from_bytes(&env, &bytes).err(),
            Some(NttManagerError::InvalidMessageLength)
        );
    }
}
