#![cfg(test)]

mod common;
#[path = "common/messages.rs"]
mod messages;

use common::manager::{MockNttManager, MockNttManagerClient};
use common::setup;
use common::wormhole::{MockWormholeCore, MockWormholeCoreClient};
use messages::build_transceiver_payload;
use soroban_ntt_client::Mode;
use soroban_sdk::{
    testutils::{Address as _, MockAuth, MockAuthInvoke},
    Address, Bytes, BytesN, Env, Error, IntoVal,
};
use stellar_ntt_transceiver::{TransceiverContract, TransceiverContractClient};

const PEER_CHAIN: u32 = 2;
const PEER_EMITTER: [u8; 32] = [0xCC; 32];
const SOURCE_MANAGER: [u8; 32] = [0x11; 32];

/// The admin calls check the manager's current owner, not an owner fixed at
/// deploy: after the manager's owner changes, each one asks the new owner to
/// authorize. Catches the transceiver keeping its own owner, which a manager
/// ownership handover would leave with the old key. `upgrade` shares the check
/// but cannot succeed without an installed wasm, so only its rejection is
/// covered, below.
#[test]
fn admin_follows_manager_owner() {
    let env = Env::default();
    env.mock_all_auths();
    let t = setup(&env);
    let manager = MockNttManagerClient::new(&env, &t.get_manager());
    let old_owner = manager.get_owner().unwrap();
    let new_owner = Address::generate(&env);
    manager.set_owner(&new_owner);
    let peer = BytesN::from_array(&env, &PEER_EMITTER);

    env.mock_auths(&[MockAuth {
        address: &old_owner,
        invoke: &MockAuthInvoke {
            contract: &t.address,
            fn_name: "set_peer",
            args: (PEER_CHAIN, peer.clone()).into_val(&env),
            sub_invokes: &[],
        },
    }]);
    assert!(t.try_set_peer(&PEER_CHAIN, &peer).is_err());

    env.mock_all_auths();
    t.set_peer(&PEER_CHAIN, &peer);
    assert_eq!(env.auths()[0].0, new_owner);
    t.set_peer_enabled(&PEER_CHAIN, &false);
    assert_eq!(env.auths()[0].0, new_owner);
    t.pause(&new_owner);
    assert_eq!(env.auths()[0].0, new_owner);
    t.unpause(&new_owner);
    assert_eq!(env.auths()[0].0, new_owner);
}

/// A manager with no owner leaves the transceiver's admin calls with nobody to
/// authorize them: they fail with `OwnerNotSet` (2100) even with every auth
/// mocked, instead of skipping the check.
#[test]
fn admin_rejected_without_manager_owner() {
    let env = Env::default();
    env.mock_all_auths();
    let token = Address::generate(&env);
    let manager = env.register(MockNttManager, (token, Mode::Burning, 7u32));
    let core = env.register(MockWormholeCore, (0u64,));
    let t =
        TransceiverContractClient::new(&env, &env.register(TransceiverContract, (&manager, &core)));

    assert_eq!(
        t.try_set_peer(&PEER_CHAIN, &BytesN::from_array(&env, &PEER_EMITTER)),
        Err(Err(Error::from_contract_error(2100).into()))
    );
}

/// `unpause` clears the gate for every entrypoint: after pause then unpause, both
/// outbound `send_message` and inbound `receive_message` work again. Catches a
/// sticky pause flag or an unpause that only frees one direction.
#[test]
fn unpause_restores_io() {
    let env = Env::default();
    env.mock_all_auths();
    let t = setup(&env);
    let core = MockWormholeCoreClient::new(&env, &t.get_wormhole_core());
    let owner = MockNttManagerClient::new(&env, &t.get_manager())
        .get_owner()
        .unwrap();
    let peer = BytesN::from_array(&env, &PEER_EMITTER);
    t.set_peer(&PEER_CHAIN, &peer);

    t.pause(&owner);
    t.unpause(&owner);
    assert!(!t.paused());

    t.send_message(&PEER_CHAIN, &BytesN::from_array(&env, &[0xBB; 32]), &Bytes::new(&env));

    core.set_vaa(
        &PEER_CHAIN,
        &peer,
        &1,
        &build_transceiver_payload(&env, &BytesN::from_array(&env, &SOURCE_MANAGER), &t.get_manager_id(), &Bytes::new(&env)),
    );
    t.receive_message(&Bytes::new(&env));
    assert!(t.is_vaa_consumed(&PEER_CHAIN, &peer, &1));
}

/// Every owner-only entrypoint is gated: with the manager owner's authorization
/// withheld, `set_peer`, `set_peer_enabled`, `pause`, `unpause`, and `upgrade`
/// are each rejected.
#[test]
fn privileged_setters_require_owner() {
    let env = Env::default();
    env.mock_all_auths();
    let t = setup(&env);
    let owner = MockNttManagerClient::new(&env, &t.get_manager())
        .get_owner()
        .unwrap();
    let emitter = BytesN::from_array(&env, &[1u8; 32]);
    let hash = BytesN::from_array(&env, &[2u8; 32]);

    env.mock_auths(&[]); // owner no longer authorizes anything
    assert!(t.try_set_peer(&3, &emitter).is_err());
    assert!(t.try_set_peer_enabled(&3, &true).is_err());
    assert!(t.try_pause(&owner).is_err());
    assert!(t.try_unpause(&owner).is_err());
    assert!(t.try_upgrade(&hash).is_err());
}
