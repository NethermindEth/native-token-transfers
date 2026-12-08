#![no_std]

mod inbound;
mod outbound;
mod peers;
mod state;
mod storage;

use soroban_ntt_client::{
    flatten_call, validate_chain_id, NttManagerClient, PeerInfo, TransceiverError,
    TransceiverInterface, WormholeTransceiverInterface, WORMHOLE_TRANSCEIVER_TYPE,
};
use soroban_sdk::{contract, contractimpl, panic_with_error, Address, Bytes, BytesN, Env};
use stellar_contract_utils::pausable::{self, Pausable};
use stellar_macros::when_not_paused;

use storage::InstanceStorage;

#[contract]
pub struct TransceiverContract;

#[contractimpl]
impl TransceiverContract {
    pub fn __constructor(env: Env, manager: Address, wormhole_core: Address) {
        let storage = InstanceStorage::new(&env);
        storage.initialize(&manager, &wormhole_core);
        storage.set_version(1);
    }
}

#[contractimpl(contracttrait)]
impl Pausable for TransceiverContract {
    fn pause(env: &Env, _caller: Address) {
        if let Err(e) = InstanceStorage::new(env).require_manager_owner() {
            panic_with_error!(env, e);
        }
        pausable::pause(env);
    }

    fn unpause(env: &Env, _caller: Address) {
        if let Err(e) = InstanceStorage::new(env).require_manager_owner() {
            panic_with_error!(env, e);
        }
        pausable::unpause(env);
    }
}

#[contractimpl]
impl TransceiverInterface for TransceiverContract {
    fn get_manager(env: Env) -> Result<Address, TransceiverError> {
        InstanceStorage::new(&env).manager()
    }

    fn get_manager_id(env: Env) -> Result<BytesN<32>, TransceiverError> {
        InstanceStorage::new(&env).manager_id()
    }

    fn get_manager_token(env: Env) -> Result<Address, TransceiverError> {
        let manager = InstanceStorage::new(&env).manager()?;
        flatten_call(
            NttManagerClient::new(&env, &manager).try_get_token(),
            TransceiverError::ManagerQueryFailed,
        )
    }

    fn get_version(env: Env) -> u32 {
        InstanceStorage::new(&env).version()
    }

    fn get_transceiver_type(env: Env) -> Bytes {
        Bytes::from_array(&env, &WORMHOLE_TRANSCEIVER_TYPE)
    }

    #[when_not_paused]
    fn send_message(
        env: Env,
        recipient_chain: u32,
        recipient_manager: BytesN<32>,
        manager_payload: Bytes,
    ) -> Result<(), TransceiverError> {
        validate_chain_id(recipient_chain).ok_or(TransceiverError::ChainIdTooLarge)?;
        outbound::send_message(&env, recipient_chain, recipient_manager, manager_payload)
    }

    fn quote_delivery_price(env: Env, recipient_chain: u32) -> Result<i128, TransceiverError> {
        validate_chain_id(recipient_chain).ok_or(TransceiverError::ChainIdTooLarge)?;
        outbound::quote_delivery_price(&env)
    }

    fn upgrade(env: Env, new_wasm_hash: BytesN<32>) -> Result<(), TransceiverError> {
        InstanceStorage::new(&env).require_manager_owner()?;
        env.deployer().update_current_contract_wasm(new_wasm_hash);
        Ok(())
    }
}

#[contractimpl]
impl WormholeTransceiverInterface for TransceiverContract {
    fn get_wormhole_core(env: Env) -> Result<Address, TransceiverError> {
        InstanceStorage::new(&env).wormhole_core()
    }

    fn set_peer(env: Env, chain_id: u32, emitter: BytesN<32>) -> Result<(), TransceiverError> {
        InstanceStorage::new(&env).require_manager_owner()?;
        validate_chain_id(chain_id).ok_or(TransceiverError::ChainIdTooLarge)?;
        peers::set_peer(&env, chain_id, emitter)
    }

    fn set_peer_enabled(
        env: Env,
        chain_id: u32,
        enabled: bool,
    ) -> Result<(), TransceiverError> {
        InstanceStorage::new(&env).require_manager_owner()?;
        validate_chain_id(chain_id).ok_or(TransceiverError::ChainIdTooLarge)?;
        peers::set_peer_enabled(&env, chain_id, enabled)
    }

    fn get_peer(env: Env, chain_id: u32) -> Option<BytesN<32>> {
        peers::get_peer(&env, chain_id)
    }

    fn get_peer_info(env: Env, chain_id: u32) -> Option<PeerInfo> {
        peers::get_peer_info(&env, chain_id)
    }

    fn is_peer_enabled(env: Env, chain_id: u32) -> bool {
        peers::is_peer_enabled(&env, chain_id)
    }

    #[when_not_paused]
    fn receive_message(env: Env, vaa_bytes: Bytes) -> Result<(), TransceiverError> {
        inbound::receive_message(&env, vaa_bytes)
    }

    fn is_vaa_consumed(
        env: Env,
        emitter_chain: u32,
        emitter_address: BytesN<32>,
        sequence: u64,
    ) -> bool {
        inbound::is_vaa_consumed(&env, emitter_chain, &emitter_address, sequence)
    }

    #[when_not_paused]
    fn broadcast_id(env: Env, payer: Address) -> Result<(), TransceiverError> {
        payer.require_auth();
        outbound::broadcast_id(&env, &payer)
    }

    #[when_not_paused]
    fn broadcast_peer(env: Env, payer: Address, chain_id: u32) -> Result<(), TransceiverError> {
        payer.require_auth();
        validate_chain_id(chain_id).ok_or(TransceiverError::ChainIdTooLarge)?;
        outbound::broadcast_peer(&env, &payer, chain_id)
    }
}
