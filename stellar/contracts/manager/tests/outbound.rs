#![cfg(test)]

mod common;
#[path = "common/token.rs"]
mod token;
#[path = "common/transceiver.rs"]
mod transceiver;

use std::rc::Rc;

use common::{setup_manager, setup_manager_with_token};
use soroban_env_host::{storage::AccessType, ContractInvocationEvent};
use soroban_ntt_client::{
    native_token, sequence_to_message_id, Mode, NttManagerError, NttManagerMessage,
    OutboundTransferCancelled, OutboundTransferQueued, OutboundTransferRateLimited, TransferResult,
    TransferSent, TrimmedAmount,
};
use soroban_sdk::{
    auth::{ContractContext, InvokerContractAuthEntry, SubContractInvocation},
    testutils::{Address as _, Events as _, Ledger as _, MockAuth, MockAuthInvoke},
    token::{StellarAssetClient, TokenClient},
    vec, Address, Bytes, BytesN, Env, Event, IntoVal, Symbol,
};
use stellar_ntt_manager::ManagerContractClient;
use token::{FeeToken, FeeTokenClient, MockToken, MockTokenClient};
use transceiver::{add_transceiver, MockTransceiver, MockTransceiverClient};
use wormhole_soroban_client::hash_address;

const OUR_CHAIN: u32 = 2;
const DEST_CHAIN: u32 = 6;
const PEER_MANAGER: [u8; 32] = [0x11; 32];
const RECIPIENT: [u8; 32] = [0x22; 32];

/// Manager over a 7-decimal SAC with one enabled transceiver and a peer at
/// DEST_CHAIN, plus a sender funded with 1000 units. Returns owner, client,
/// token, transceiver, and sender.
fn outbound_setup<'a>(
    env: &Env,
    mode: Mode,
    outbound_limit: i128,
) -> (Address, ManagerContractClient<'a>, Address, Address, Address) {
    let (owner, token, client) = setup_manager(env, mode, OUR_CHAIN, outbound_limit, 3600);
    let transceiver = add_transceiver(env, &client, 0, false);
    client.set_peer(
        &DEST_CHAIN,
        &BytesN::from_array(env, &PEER_MANAGER),
        &7,
        &u64::MAX.into(),
    );
    let sender = Address::generate(env);
    StellarAssetClient::new(env, &token).mint(&sender, &1000);
    (owner, client, token, transceiver, sender)
}

/// A locking transfer moves tokens into the manager and dispatches a correctly
/// built NTT message to each transceiver, returning an immediate result and
/// emitting `TransferSent`.
#[test]
fn transfer_locks_tokens_and_dispatches() {
    let env = Env::default();
    env.mock_all_auths();
    let (_, client, token, transceiver, sender) =
        outbound_setup(&env, Mode::Locking, u64::MAX.into());
    let recipient = BytesN::from_array(&env, &RECIPIENT);

    let result = client.transfer(&sender, &100, &DEST_CHAIN, &recipient, &false);
    assert!(!result.queued);
    assert_eq!(result.queue_id, None);
    assert_eq!(result.sequence, 1);
    assert_eq!(
        env.events().all().filter_by_contract(&client.address),
        std::vec![TransferSent {
            recipient_chain: DEST_CHAIN,
            digest: result.digest.clone(),
            recipient: recipient.clone(),
            amount: 100,
            fee: 0,
            msg_sequence: 1,
        }
        .to_xdr(&env, &client.address)]
    );

    // The manager dispatched the message the peer chain expects.
    let sent = MockTransceiverClient::new(&env, &transceiver).last_sent().unwrap();
    assert_eq!(sent.recipient_chain, DEST_CHAIN);
    assert_eq!(sent.recipient_manager, BytesN::from_array(&env, &PEER_MANAGER));
    let decoded = NttManagerMessage::from_bytes(&env, &sent.manager_payload).unwrap();
    assert_eq!(decoded.id, sequence_to_message_id(&env, 1));
    assert_eq!(decoded.sender, hash_address(&env, &sender));
    assert_eq!(decoded.payload.to, recipient);
    assert_eq!(decoded.payload.to_chain, DEST_CHAIN);
    assert_eq!(decoded.payload.amount, TrimmedAmount::new(100, 7).unwrap());
    assert_eq!(decoded.payload.source_token, hash_address(&env, &token));

    let mock = TokenClient::new(&env, &token);
    assert_eq!(mock.balance(&sender), 900);
    assert_eq!(mock.balance(&client.address), 100);
}

/// `transfer_with_payload` threads the caller's additional payload into the
/// dispatched NTT message. A dropped or unserialized payload would silently
/// deliver the transfer without the data the destination contract expects.
#[test]
fn transfer_with_payload_dispatches_additional_payload() {
    let env = Env::default();
    env.mock_all_auths();
    let (_, client, _, transceiver, sender) = outbound_setup(&env, Mode::Locking, u64::MAX.into());
    let recipient = BytesN::from_array(&env, &RECIPIENT);
    let payload = Bytes::from_array(&env, &[0xDE, 0xAD, 0xBE, 0xEF]);

    client.transfer_with_payload(&sender, &100, &DEST_CHAIN, &recipient, &false, &payload);

    let sent = MockTransceiverClient::new(&env, &transceiver).last_sent().unwrap();
    let decoded = NttManagerMessage::from_bytes(&env, &sent.manager_payload).unwrap();
    assert_eq!(decoded.payload.additional_payload, Some(payload));
}

/// An empty payload is sent as no payload, since Solana cannot parse a
/// trailing zero length.
#[test]
fn transfer_with_empty_payload_sends_no_payload() {
    let env = Env::default();
    env.mock_all_auths();
    let (_, client, _, transceiver, sender) = outbound_setup(&env, Mode::Locking, u64::MAX.into());
    let recipient = BytesN::from_array(&env, &RECIPIENT);
    let payload = Bytes::new(&env);

    client.transfer_with_payload(&sender, &100, &DEST_CHAIN, &recipient, &false, &payload);

    let sent = MockTransceiverClient::new(&env, &transceiver)
        .last_sent()
        .unwrap();
    let decoded = NttManagerMessage::from_bytes(&env, &sent.manager_payload).unwrap();
    assert_eq!(decoded.payload.additional_payload, None);
}

/// A burning transfer reduces the sender's balance without the manager holding
/// custody (supply leaves this chain), and still dispatches the message.
#[test]
fn transfer_burns_supply_and_dispatches() {
    let env = Env::default();
    env.mock_all_auths();
    let (_, client, token, transceiver, sender) =
        outbound_setup(&env, Mode::Burning, u64::MAX.into());
    let recipient = BytesN::from_array(&env, &RECIPIENT);

    let result = client.transfer(&sender, &100, &DEST_CHAIN, &recipient, &false);
    assert!(!result.queued);

    let mock = TokenClient::new(&env, &token);
    assert_eq!(mock.balance(&sender), 900);
    assert_eq!(mock.balance(&client.address), 0);
    assert!(MockTransceiverClient::new(&env, &transceiver).last_sent().is_some());
}

/// `transfer` rejects a zero amount (`ZeroAmount`), the zero recipient
/// (`InvalidRecipient`), and a chain with no registered peer (`PeerNotFound`).
#[test]
fn transfer_rejects_invalid_inputs() {
    let env = Env::default();
    env.mock_all_auths();
    let (_, _, client) = setup_manager(&env, Mode::Locking, OUR_CHAIN, u64::MAX.into(), 3600);
    let sender = Address::generate(&env);
    let recipient = BytesN::from_array(&env, &RECIPIENT);
    let zero = BytesN::from_array(&env, &[0u8; 32]);

    assert_eq!(
        client.try_transfer(&sender, &0, &DEST_CHAIN, &recipient, &false),
        Err(Ok(NttManagerError::ZeroAmount))
    );
    assert_eq!(
        client.try_transfer(&sender, &100, &DEST_CHAIN, &zero, &false),
        Err(Ok(NttManagerError::InvalidRecipient))
    );
    assert_eq!(
        client.try_transfer(&sender, &100, &DEST_CHAIN, &recipient, &false),
        Err(Ok(NttManagerError::PeerNotFound))
    );
}

/// A transfer to a configured peer with no enabled transceiver is rejected
/// (`NoEnabledTransceivers`) — there is no path to deliver it.
#[test]
fn transfer_requires_enabled_transceiver() {
    let env = Env::default();
    env.mock_all_auths();
    let (_, _, client) = setup_manager(&env, Mode::Locking, OUR_CHAIN, u64::MAX.into(), 3600);
    client.set_peer(
        &DEST_CHAIN,
        &BytesN::from_array(&env, &PEER_MANAGER),
        &7,
        &u64::MAX.into(),
    );
    let sender = Address::generate(&env);
    let recipient = BytesN::from_array(&env, &RECIPIENT);

    assert_eq!(
        client.try_transfer(&sender, &100, &DEST_CHAIN, &recipient, &false),
        Err(Ok(NttManagerError::NoEnabledTransceivers))
    );
}

/// When a transceiver's `send_message` fails, the manager surfaces
/// `TransceiverCallFailed` and the whole transfer reverts (tokens not taken).
#[test]
fn transfer_propagates_transceiver_send_failure() {
    let env = Env::default();
    env.mock_all_auths();
    let (_, token, client) = setup_manager(&env, Mode::Locking, OUR_CHAIN, u64::MAX.into(), 3600);
    let failing = env.register(MockTransceiver, (0i128, false, true));
    client.set_transceiver(&failing);
    client.set_peer(
        &DEST_CHAIN,
        &BytesN::from_array(&env, &PEER_MANAGER),
        &7,
        &u64::MAX.into(),
    );
    let sender = Address::generate(&env);
    StellarAssetClient::new(&env, &token).mint(&sender, &1000);
    let recipient = BytesN::from_array(&env, &RECIPIENT);

    assert_eq!(
        client.try_transfer(&sender, &100, &DEST_CHAIN, &recipient, &false),
        Err(Ok(NttManagerError::TransceiverCallFailed))
    );
    assert_eq!(TokenClient::new(&env, &token).balance(&sender), 1000);
}

/// An over-limit transfer with `should_queue` is custodied and queued (not
/// dispatched), emitting `OutboundTransferRateLimited` then
/// `OutboundTransferQueued`.
#[test]
fn transfer_queues_when_rate_limited() {
    let env = Env::default();
    env.mock_all_auths();
    let (_, client, token, transceiver, sender) = outbound_setup(&env, Mode::Locking, 50);
    let recipient = BytesN::from_array(&env, &RECIPIENT);

    let result = client.transfer(&sender, &100, &DEST_CHAIN, &recipient, &true);
    assert!(result.queued);
    assert_eq!(result.sequence, 1);
    assert_eq!(
        env.events().all().filter_by_contract(&client.address),
        std::vec![
            OutboundTransferRateLimited {
                sender: sender.clone(),
                sequence: 1,
                amount: 100,
                current_capacity: 50,
            }
            .to_xdr(&env, &client.address),
            OutboundTransferQueued {
                queue_sequence: 1,
                sender: sender.clone(),
                id: 0,
            }
            .to_xdr(&env, &client.address),
        ]
    );

    let queued = client.get_outbound_queue_item(&sender, &0).unwrap();
    assert_eq!(queued.amount.amount, 100);
    assert_eq!(queued.sender, sender);
    assert_eq!(queued.sequence, 1);
    assert_eq!(client.get_outbound_queue_nonce(&sender), 1);
    assert!(MockTransceiverClient::new(&env, &transceiver).last_sent().is_none());
    assert_eq!(TokenClient::new(&env, &token).balance(&sender), 900);
}

/// Each queued transfer returns the id its sender's queue holds it under, and
/// that id completes it.
#[test]
fn queued_transfer_returns_its_queue_id() {
    let env = Env::default();
    env.mock_all_auths();
    let (_, client, token, _, sender) = outbound_setup(&env, Mode::Locking, 50);
    let other = Address::generate(&env);
    StellarAssetClient::new(&env, &token).mint(&other, &1000);
    let recipient = BytesN::from_array(&env, &RECIPIENT);
    let queue = |from: &Address| {
        client
            .transfer(from, &100, &DEST_CHAIN, &recipient, &true)
            .queue_id
    };

    assert_eq!(queue(&sender), Some(0));
    assert_eq!(queue(&sender), Some(1));
    assert_eq!(queue(&other), Some(0));

    let item = client.get_outbound_queue_item(&sender, &1).unwrap();
    env.ledger().set_timestamp(item.release_timestamp);
    client.complete_queued_transfer(&sender, &sender, &1);
    assert!(client.get_outbound_queue_item(&sender, &1).is_none());
}

/// Locking custody rejects a token whose `transfer` credits the manager less
/// than the amount, so nothing is sent or locked.
#[test]
fn locking_rejects_fee_on_transfer_token() {
    let env = Env::default();
    env.mock_all_auths();
    let token = env.register(FeeToken, ());
    let (_, client) = setup_manager_with_token(
        &env,
        Mode::Locking,
        OUR_CHAIN,
        u64::MAX.into(),
        3600,
        &token,
    );
    let transceiver = add_transceiver(&env, &client, 0, false);
    client.set_peer(
        &DEST_CHAIN,
        &BytesN::from_array(&env, &PEER_MANAGER),
        &7,
        &u64::MAX.into(),
    );
    let sender = Address::generate(&env);
    let token = FeeTokenClient::new(&env, &token);
    token.mint(&sender, &100_000);
    let recipient = BytesN::from_array(&env, &RECIPIENT);

    assert_eq!(
        client.try_transfer(&sender, &10_000, &DEST_CHAIN, &recipient, &false),
        Err(Ok(NttManagerError::BadAmountAfterTransfer))
    );
    assert!(MockTransceiverClient::new(&env, &transceiver).last_sent().is_none());
    assert_eq!(token.balance(&sender), 100_000);
    assert_eq!(token.balance(&client.address), 0);
}

/// An over-limit transfer without `should_queue` is rejected with
/// `TransferExceedsRateLimit`.
#[test]
fn transfer_rejects_over_limit_without_queue() {
    let env = Env::default();
    env.mock_all_auths();
    let (_, client, _, _, sender) = outbound_setup(&env, Mode::Locking, 50);
    let recipient = BytesN::from_array(&env, &RECIPIENT);

    assert_eq!(
        client.try_transfer(&sender, &100, &DEST_CHAIN, &recipient, &false),
        Err(Ok(NttManagerError::TransferExceedsRateLimit))
    );
}

/// In burning mode an over-limit transfer without `should_queue` returns
/// `TransferExceedsRateLimit` even when the manager cannot mint: the host rolls
/// the burn back rather than the manager minting it back.
#[test]
fn transfer_over_limit_without_queue_returns_62_when_manager_cannot_mint() {
    let env = Env::default();
    env.mock_all_auths();
    let (_, client, token, _, sender) = outbound_setup(&env, Mode::Burning, 50);
    let recipient = BytesN::from_array(&env, &RECIPIENT);

    env.mock_auths(&[MockAuth {
        address: &sender,
        invoke: &MockAuthInvoke {
            contract: &client.address,
            fn_name: "transfer",
            args: (
                sender.clone(),
                100i128,
                DEST_CHAIN,
                recipient.clone(),
                false,
            )
                .into_val(&env),
            sub_invokes: &[MockAuthInvoke {
                contract: &token,
                fn_name: "burn",
                args: (sender.clone(), 100i128).into_val(&env),
                sub_invokes: &[],
            }],
        },
    }]);
    assert_eq!(
        client.try_transfer(&sender, &100, &DEST_CHAIN, &recipient, &false),
        Err(Ok(NttManagerError::TransferExceedsRateLimit))
    );
}

/// A queued transfer cannot complete before its release window
/// (`TransferNotReleasable`); after advancing the ledger it dispatches, and a
/// second completion fails because the entry is consumed (`TransferNotQueued`).
#[test]
fn complete_queued_transfer_releases_after_window() {
    let env = Env::default();
    env.mock_all_auths();
    let (_, client, _, transceiver, sender) = outbound_setup(&env, Mode::Locking, 50);
    let recipient = BytesN::from_array(&env, &RECIPIENT);

    client.transfer(&sender, &100, &DEST_CHAIN, &recipient, &true);

    assert_eq!(
        client.try_complete_queued_transfer(&sender, &sender, &0),
        Err(Ok(NttManagerError::TransferNotReleasable))
    );

    let release_at = client.get_outbound_queue_item(&sender, &0).unwrap().release_timestamp;
    env.ledger().set_timestamp(release_at);

    let completed = client.complete_queued_transfer(&sender, &sender, &0);
    assert!(!completed.queued);
    assert_eq!(completed.queue_id, None);
    assert!(MockTransceiverClient::new(&env, &transceiver).last_sent().is_some());

    assert_eq!(
        client.try_complete_queued_transfer(&sender, &sender, &0),
        Err(Ok(NttManagerError::TransferNotQueued))
    );
}

/// Completing a queued transfer sends it under the queue sequence, so the
/// sequence and digest returned at queue time are the ones on the wire, and no
/// second sequence is taken.
#[test]
fn complete_queued_transfer_reuses_queue_sequence() {
    let env = Env::default();
    env.mock_all_auths();
    let (_, client, _, transceiver, sender) = outbound_setup(&env, Mode::Locking, 50);
    let recipient = BytesN::from_array(&env, &RECIPIENT);

    let queued = client.transfer(&sender, &100, &DEST_CHAIN, &recipient, &true);
    let release_at = client.get_outbound_queue_item(&sender, &0).unwrap().release_timestamp;
    env.ledger().set_timestamp(release_at);

    let completed = client.complete_queued_transfer(&sender, &sender, &0);
    assert_eq!(completed.sequence, queued.sequence);
    assert_eq!(completed.digest, queued.digest);
    assert_eq!(
        env.events().all().filter_by_contract(&client.address),
        std::vec![TransferSent {
            recipient_chain: DEST_CHAIN,
            digest: queued.digest,
            recipient,
            amount: 100,
            fee: 0,
            msg_sequence: 1,
        }
        .to_xdr(&env, &client.address)]
    );
    let sent = MockTransceiverClient::new(&env, &transceiver).last_sent().unwrap();
    let decoded = NttManagerMessage::from_bytes(&env, &sent.manager_payload).unwrap();
    assert_eq!(decoded.id, sequence_to_message_id(&env, 1));
    assert_eq!(client.get_next_sequence(), 2);
}

/// Only the original sender reaches a queued transfer (`TransferNotQueued` for
/// anyone else); cancelling refunds the sender, emits `OutboundTransferCancelled`,
/// and consumes the entry (`TransferNotQueued` on retry).
#[test]
fn cancel_queued_transfer_refunds_sender() {
    let env = Env::default();
    env.mock_all_auths();
    let (_, client, token, _, sender) = outbound_setup(&env, Mode::Locking, 50);
    let recipient = BytesN::from_array(&env, &RECIPIENT);

    let queued = client.transfer(&sender, &100, &DEST_CHAIN, &recipient, &true);
    let sequence = queued.sequence;
    assert_eq!(TokenClient::new(&env, &token).balance(&sender), 900);

    let stranger = Address::generate(&env);
    assert_eq!(
        client.try_cancel_queued_transfer(&stranger, &0),
        Err(Ok(NttManagerError::TransferNotQueued))
    );

    client.cancel_queued_transfer(&sender, &0);
    assert_eq!(
        env.events().all().filter_by_contract(&client.address),
        std::vec![OutboundTransferCancelled {
            sequence,
            recipient: sender.clone(),
            amount: 100,
        }
        .to_xdr(&env, &client.address)]
    );

    assert_eq!(TokenClient::new(&env, &token).balance(&sender), 1000);
    assert_eq!(
        client.try_cancel_queued_transfer(&sender, &0),
        Err(Ok(NttManagerError::TransferNotQueued))
    );
}

/// `complete_queued_transfer` is gated by `#[when_not_paused]`: while paused it
/// trips `EnforcedPause` (1000), surfaced as a host contract error.
#[test]
fn complete_queued_transfer_blocked_when_paused() {
    let env = Env::default();
    env.mock_all_auths();
    let (owner, client, _, _, sender) = outbound_setup(&env, Mode::Locking, 50);
    let recipient = BytesN::from_array(&env, &RECIPIENT);

    client.transfer(&sender, &100, &DEST_CHAIN, &recipient, &true);
    client.pause(&owner);

    assert_eq!(
        client.try_complete_queued_transfer(&sender, &sender, &0),
        Err(Err(soroban_sdk::InvokeError::Contract(1000)))
    );
}

/// `cancel_queued_transfer` is also gated, as on EVM: while paused the sender
/// cannot take the queued amount back, and after unpausing the cancel refunds.
#[test]
fn cancel_queued_transfer_blocked_when_paused() {
    let env = Env::default();
    env.mock_all_auths();
    let (owner, client, token, _, sender) = outbound_setup(&env, Mode::Locking, 50);
    let recipient = BytesN::from_array(&env, &RECIPIENT);

    client.transfer(&sender, &100, &DEST_CHAIN, &recipient, &true);
    client.pause(&owner);

    assert_eq!(
        client.try_cancel_queued_transfer(&sender, &0),
        Err(Err(soroban_sdk::InvokeError::Contract(1000)))
    );
    assert_eq!(TokenClient::new(&env, &token).balance(&sender), 900);

    client.unpause(&owner);
    client.cancel_queued_transfer(&sender, &0);
    assert_eq!(TokenClient::new(&env, &token).balance(&sender), 1000);
}

/// A sent transfer pays each enabled transceiver its quote in XLM from the
/// sender and reports the total as the `TransferSent` fee. A transceiver that
/// can't quote fails the transfer rather than going unpaid.
#[test]
fn transfer_pays_transceiver_fees() {
    let env = Env::default();
    env.mock_all_auths();
    let (_, client, _, _, sender) = outbound_setup(&env, Mode::Locking, u64::MAX.into());
    let first = add_transceiver(&env, &client, 100, false);
    let second = add_transceiver(&env, &client, 50, false);
    let xlm = env.register_at(&native_token(&env), MockToken, (7u32,));
    let xlm = MockTokenClient::new(&env, &xlm);
    xlm.mint(&sender, &1000);
    let recipient = BytesN::from_array(&env, &RECIPIENT);

    let result = client.transfer(&sender, &100, &DEST_CHAIN, &recipient, &false);
    assert_eq!(
        env.events().all().filter_by_contract(&client.address),
        std::vec![TransferSent {
            recipient_chain: DEST_CHAIN,
            digest: result.digest,
            recipient: recipient.clone(),
            amount: 100,
            fee: 150,
            msg_sequence: result.sequence,
        }
        .to_xdr(&env, &client.address)]
    );

    assert_eq!(xlm.balance(&sender), 850);
    assert_eq!(xlm.balance(&first), 100);
    assert_eq!(xlm.balance(&second), 50);

    add_transceiver(&env, &client, 0, true);
    assert_eq!(
        client.try_transfer(&sender, &100, &DEST_CHAIN, &recipient, &false),
        Err(Ok(NttManagerError::TransceiverCallFailed))
    );
}

/// Queueing charges no fee. Completing the transfer needs `payer`'s signature
/// and charges the quotes to `payer`. The payer can't be the manager itself,
/// whose XLM custody its own token call would otherwise authorize.
#[test]
fn complete_queued_transfer_charges_payer() {
    let env = Env::default();
    env.mock_all_auths();
    let (_, client, _, _, sender) = outbound_setup(&env, Mode::Locking, 50);
    let transceiver = add_transceiver(&env, &client, 100, false);
    let payer = Address::generate(&env);
    let xlm = env.register_at(&native_token(&env), MockToken, (7u32,));
    let xlm = MockTokenClient::new(&env, &xlm);
    xlm.mint(&payer, &1000);
    xlm.mint(&client.address, &1000);
    let recipient = BytesN::from_array(&env, &RECIPIENT);

    client.transfer(&sender, &100, &DEST_CHAIN, &recipient, &true);
    let entry = client.get_outbound_queue_item(&sender, &0).unwrap();
    env.ledger().set_timestamp(entry.release_timestamp);

    env.mock_auths(&[]);
    for unsigned in [&payer, &client.address] {
        assert!(client
            .try_complete_queued_transfer(unsigned, &sender, &0)
            .is_err());
    }
    env.mock_all_auths();
    client.complete_queued_transfer(&payer, &sender, &0);

    assert_eq!(xlm.balance(&sender), 0);
    assert_eq!(xlm.balance(&payer), 900);
    assert_eq!(xlm.balance(&client.address), 1000);
    assert_eq!(xlm.balance(&transceiver), 100);
}

/// Each transfer gets a distinct sequence, so two otherwise-identical transfers
/// produce distinct digests and cannot collide on the receiving side.
#[test]
fn repeated_transfers_produce_distinct_digests() {
    let env = Env::default();
    env.mock_all_auths();
    let (_, client, _, _, sender) = outbound_setup(&env, Mode::Locking, u64::MAX.into());
    let recipient = BytesN::from_array(&env, &RECIPIENT);

    let first = client.transfer(&sender, &100, &DEST_CHAIN, &recipient, &false);
    let second = client.transfer(&sender, &100, &DEST_CHAIN, &recipient, &false);

    assert_eq!(first.sequence, 1);
    assert_eq!(second.sequence, 2);
    assert_ne!(first.digest, second.digest);
}

/// Manager with an outbound limit of 50 and the transceiver contract as a
/// sender holding 1000 units. A contract sender authorizes by invocation, so
/// its transfer needs no auth nonce entry in the footprint.
fn contract_sender_setup<'a>(env: &Env) -> (ManagerContractClient<'a>, Address, Address) {
    env.mock_all_auths();
    let (_, client, token, sender, _) = outbound_setup(env, Mode::Locking, 50);
    StellarAssetClient::new(env, &token).mint(&sender, &1000);
    (client, token, sender)
}

/// Queues 100 units from the contract `sender`, authorizing the custody
/// transfer as that contract.
fn queue_from_contract(
    env: &Env,
    client: &ManagerContractClient,
    token: &Address,
    sender: &Address,
) -> TransferResult {
    env.set_auths(&[]);
    env.as_contract(sender, || {
        env.authorize_as_current_contract(vec![
            env,
            InvokerContractAuthEntry::Contract(SubContractInvocation {
                context: ContractContext {
                    contract: token.clone(),
                    fn_name: Symbol::new(env, "transfer"),
                    args: (sender.clone(), client.address.clone(), 100i128).into_val(env),
                },
                sub_invocations: vec![env],
            }),
        ]);
        client.transfer(sender, &100, &DEST_CHAIN, &BytesN::from_array(env, &RECIPIENT), &true)
    })
}

/// A queued transfer touches only the keys its simulation declared, even when
/// another sender's transfer lands first and takes the next sequence.
#[test]
fn queued_transfer_survives_other_sender_race() {
    // The ledger after the transfer on an unraced ledger holds every key a
    // simulation records.
    let simulation = Env::default();
    let (client, token, sender) = contract_sender_setup(&simulation);
    assert!(queue_from_contract(&simulation, &client, &token, &sender).queued);
    let recorded = simulation.to_ledger_snapshot().ledger_entries;

    let env = Env::default();
    let (client, token, sender) = contract_sender_setup(&env);
    let other = Address::generate(&env);
    StellarAssetClient::new(&env, &token).mint(&other, &1000);
    let recipient = BytesN::from_array(&env, &RECIPIENT);
    assert!(client.transfer(&other, &100, &DEST_CHAIN, &recipient, &true).queued);

    let existing = env.to_ledger_snapshot().ledger_entries;
    let created: std::vec::Vec<_> = recorded
        .into_iter()
        .map(|(key, _)| key)
        .filter(|key| existing.iter().all(|(e, _)| e != key))
        .collect();
    let hook = move |host: &soroban_env_host::Host, event| {
        if !matches!(event, ContractInvocationEvent::Start) {
            return;
        }
        for (key, (entry, live_until)) in &existing {
            let entry = Some((Rc::new((**entry).clone()), *live_until));
            host.setup_storage_entry(Rc::new((**key).clone()), entry, AccessType::ReadWrite)
                .unwrap();
        }
        for key in &created {
            host.setup_storage_entry(Rc::new((**key).clone()), None, AccessType::ReadWrite)
                .unwrap();
        }
        host.switch_to_enforcing_storage().unwrap();
    };
    env.host().set_top_contract_invocation_hook(Some(Rc::new(hook))).unwrap();

    assert!(queue_from_contract(&env, &client, &token, &sender).queued);
}
