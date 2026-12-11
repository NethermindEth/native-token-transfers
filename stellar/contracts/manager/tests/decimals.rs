#![cfg(test)]

mod common;
#[path = "common/token.rs"]
mod token;
#[path = "common/transceiver.rs"]
mod transceiver;

use common::{setup_manager, setup_manager_with_token};
use soroban_ntt_client::{
    InboundTransferLimitUpdated, Mode, NttManagerError, NttManagerMessage,
    OutboundTransferCancelled, OutboundTransferLimitUpdated, OutboundTransferQueued,
    OutboundTransferRateLimited, PeerUpdated, TransferSent, TrimmedAmount,
};
use soroban_sdk::{
    symbol_short,
    testutils::{Address as _, Events as _, Ledger as _},
    Address, BytesN, Env, Event,
};
use token::{MockToken, MockTokenClient};
use transceiver::{add_transceiver, MockTransceiverClient};

const OUR_CHAIN: u32 = 2;
const DEST_CHAIN: u32 = 6;

/// `token_decimals` reads the token on every call rather than a value cached
/// at construction, so it reports a change made after deployment.
#[test]
fn token_decimals_reads_token_live() {
    let env = Env::default();
    let token = env.register(MockToken, (7u32,));
    let (_, client) = setup_manager_with_token(
        &env,
        Mode::Locking,
        OUR_CHAIN,
        u64::MAX.into(),
        3600,
        &token,
    );

    env.as_contract(&token, || {
        env.storage().instance().set(&symbol_short!("dec"), &9u32)
    });

    assert_eq!(client.token_decimals(), 9);
}

/// Amounts are normalized to at most 8 decimals (`MAX_DECIMALS`): on an
/// 18-decimal token the sub-precision remainder is dust that stays with the
/// sender, only the trimmed amount is custodied, and the trimmed value (at 8
/// decimals) is what gets dispatched.
#[test]
fn transfer_retains_sub_precision_dust() {
    let env = Env::default();
    env.mock_all_auths();
    let token = env.register(MockToken, (18u32,));
    let scale = 10_000_000_000i128; // 10^(18 - 8)
    let limit = i128::from(u64::MAX) * scale;
    let (_, client) = setup_manager_with_token(&env, Mode::Locking, OUR_CHAIN, limit, 3600, &token);
    let transceiver = add_transceiver(&env, &client, 0, false);
    client.set_peer(
        &DEST_CHAIN,
        &BytesN::from_array(&env, &[0xAA; 32]),
        &8,
        &limit,
    );
    let sender = Address::generate(&env);

    let amount = 250 * scale + 42; // 42 is below the trim precision -> dust
    MockTokenClient::new(&env, &token).mint(&sender, &amount);
    let recipient = BytesN::from_array(&env, &[0x22; 32]);

    client.transfer(&sender, &amount, &DEST_CHAIN, &recipient, &false);

    let mock = MockTokenClient::new(&env, &token);
    assert_eq!(mock.balance(&sender), 42); // dust retained
    assert_eq!(mock.balance(&client.address), 250 * scale); // only the trimmed amount is locked
    assert_eq!(
        client.get_outbound_capacity(),
        i128::from(u64::MAX - 250) * scale // rate-limited at 8 decimals
    );

    let sent = MockTransceiverClient::new(&env, &transceiver).last_sent().unwrap();
    let decoded = NttManagerMessage::from_bytes(&env, &sent.manager_payload).unwrap();
    assert_eq!(decoded.payload.amount, TrimmedAmount::new(250, 8).unwrap());
}

/// An amount whose trimmed or rate-limit value would exceed `u64` is rejected
/// with `AmountOverflow` before any tokens are taken.
#[test]
fn transfer_rejects_amount_overflow() {
    let env = Env::default();
    env.mock_all_auths();
    let (_, _, client) = setup_manager(&env, Mode::Locking, OUR_CHAIN, u64::MAX.into(), 3600);
    add_transceiver(&env, &client, 0, false);
    client.set_peer(
        &DEST_CHAIN,
        &BytesN::from_array(&env, &[0xAA; 32]),
        &1,
        &u64::MAX.into(),
    );
    let sender = Address::generate(&env);
    let recipient = BytesN::from_array(&env, &[0x22; 32]);

    // Local 7 decimals, peer 1 -> trim scale 10^6; this trims to u64::MAX + 1.
    let huge = (u64::MAX as i128 + 1) * 1_000_000;
    assert_eq!(
        client.try_transfer(&sender, &huge, &DEST_CHAIN, &recipient, &false),
        Err(Ok(NttManagerError::AmountOverflow))
    );

    // This trims to u64::MAX at 1 decimal, which overflows at the 7 local decimals.
    let wide = u64::MAX as i128 * 1_000_000;
    assert_eq!(
        client.try_transfer(&sender, &wide, &DEST_CHAIN, &recipient, &false),
        Err(Ok(NttManagerError::AmountOverflow))
    );
    assert_eq!(
        client.try_quote_transfer(&wide, &DEST_CHAIN),
        Err(Ok(NttManagerError::AmountOverflow))
    );
}

/// A dust-only amount trims to zero and fails with `ZeroAmount`, though a zero
/// amount would pass even an outbound limit of 0.
#[test]
fn transfer_rejects_amount_that_trims_to_zero() {
    let env = Env::default();
    env.mock_all_auths();
    let token = env.register(MockToken, (7u32,));
    let (_, client) = setup_manager_with_token(&env, Mode::Locking, OUR_CHAIN, 0, 3600, &token);
    add_transceiver(&env, &client, 0, false);
    client.set_peer(
        &DEST_CHAIN,
        &BytesN::from_array(&env, &[0xAA; 32]),
        &6,
        &u64::MAX.into(),
    );
    let sender = Address::generate(&env);
    let recipient = BytesN::from_array(&env, &[0x22; 32]);

    assert_eq!(
        client.try_transfer(&sender, &9, &DEST_CHAIN, &recipient, &false),
        Err(Ok(NttManagerError::ZeroAmount))
    );
}

/// A token with more than 255 decimals fails the deploy with `InvalidDecimals`.
#[test]
#[should_panic(expected = "Error(Contract, #3)")]
fn constructor_rejects_token_decimals_above_u8() {
    let env = Env::default();
    let token = env.register(MockToken, (256u32,));
    setup_manager_with_token(
        &env,
        Mode::Locking,
        OUR_CHAIN,
        u64::MAX.into(),
        3600,
        &token,
    );
}

/// The token's decimals are checked on every read: 256, which a `u8` cast
/// wraps to 0, fails with `InvalidDecimals` instead of sending 5 raw units
/// as 5 whole tokens.
#[test]
fn transfer_rejects_token_decimals_changed_above_u8() {
    let env = Env::default();
    env.mock_all_auths();
    let token = env.register(MockToken, (7u32,));
    let (_, client) = setup_manager_with_token(
        &env,
        Mode::Locking,
        OUR_CHAIN,
        u64::MAX.into(),
        3600,
        &token,
    );
    add_transceiver(&env, &client, 0, false);
    client.set_peer(
        &DEST_CHAIN,
        &BytesN::from_array(&env, &[0xAA; 32]),
        &8,
        &u64::MAX.into(),
    );
    let sender = Address::generate(&env);
    MockTokenClient::new(&env, &token).mint(&sender, &5);
    env.as_contract(&token, || {
        env.storage().instance().set(&symbol_short!("dec"), &256u32)
    });
    let recipient = BytesN::from_array(&env, &[0x22; 32]);

    assert_eq!(
        client.try_quote_transfer(&5, &DEST_CHAIN),
        Err(Ok(NttManagerError::InvalidDecimals))
    );
    assert_eq!(
        client.try_transfer(&sender, &5, &DEST_CHAIN, &recipient, &false),
        Err(Ok(NttManagerError::InvalidDecimals))
    );
}

/// A queued transfer's events (`OutboundTransferRateLimited` with the capacity,
/// then `OutboundTransferCancelled` or `TransferSent`) report the queued amount
/// in the token's decimals, as on EVM, not at the 8 rate-limit or 6 wire
/// decimals. 100 tokens of an 18-decimal token is 10^20, more than a `u64`
/// holds, and the 7 units of dust stay with the sender.
#[test]
fn queued_transfer_events_use_token_decimals() {
    let env = Env::default();
    env.mock_all_auths();
    let token = env.register(MockToken, (18u32,));
    let limit = 10 * 10i128.pow(18);
    let (_, client) = setup_manager_with_token(&env, Mode::Locking, OUR_CHAIN, limit, 3600, &token);
    add_transceiver(&env, &client, 0, false);
    client.set_peer(
        &DEST_CHAIN,
        &BytesN::from_array(&env, &[0xAA; 32]),
        &6,
        &u64::MAX.into(),
    );
    let sender = Address::generate(&env);
    let amount = 100 * 10i128.pow(18);
    MockTokenClient::new(&env, &token).mint(&sender, &(amount + 7));
    let recipient = BytesN::from_array(&env, &[0x22; 32]);

    let queued = client.transfer(&sender, &(amount + 7), &DEST_CHAIN, &recipient, &true);
    assert_eq!(
        env.events().all().filter_by_contract(&client.address),
        std::vec![
            OutboundTransferRateLimited {
                sender: sender.clone(),
                sequence: queued.sequence,
                amount,
                current_capacity: limit,
            }
            .to_xdr(&env, &client.address),
            OutboundTransferQueued {
                queue_sequence: queued.sequence,
                sender: sender.clone(),
                id: 0,
            }
            .to_xdr(&env, &client.address),
        ]
    );

    client.cancel_queued_transfer(&sender, &0);
    assert_eq!(
        env.events().all().filter_by_contract(&client.address),
        std::vec![OutboundTransferCancelled {
            sequence: queued.sequence,
            recipient: sender.clone(),
            amount,
        }
        .to_xdr(&env, &client.address)]
    );
    assert_eq!(
        MockTokenClient::new(&env, &token).balance(&sender),
        amount + 7
    );

    client.transfer(&sender, &(amount + 7), &DEST_CHAIN, &recipient, &true);
    let item = client.get_outbound_queue_item(&sender, &1).unwrap();
    env.ledger().set_timestamp(item.release_timestamp);
    let sent = client.complete_queued_transfer(&sender, &sender, &1);
    assert_eq!(
        env.events().all().filter_by_contract(&client.address),
        std::vec![TransferSent {
            recipient_chain: DEST_CHAIN,
            digest: sent.digest,
            recipient,
            amount,
            fee: 0,
            msg_sequence: sent.sequence,
        }
        .to_xdr(&env, &client.address)]
    );
}

/// Limits are given and reported in token units and trimmed to 8 decimals on
/// chain, rounding down: on an 18-decimal token the stored limit is
/// `150_000_000` and the trailing unit is dropped.
#[test]
fn limits_are_trimmed_with_token_decimals() {
    let env = Env::default();
    env.mock_all_auths();
    let token = env.register(MockToken, (18u32,));
    let (_, client) = setup_manager_with_token(&env, Mode::Locking, OUR_CHAIN, 0, 3600, &token);
    let limit = 1_500_000_000_000_000_001;
    let expected = 1_500_000_000_000_000_000;

    client.set_outbound_limit(&limit);
    assert_eq!(client.get_outbound_limit(), expected);
    assert_eq!(client.get_outbound_capacity(), expected);

    client.set_peer(
        &DEST_CHAIN,
        &BytesN::from_array(&env, &[0xAA; 32]),
        &8,
        &limit,
    );
    let peer = client.get_peer(&DEST_CHAIN).unwrap();
    assert_eq!(peer.inbound_rate_limit.limit, 150_000_000);
    assert_eq!(client.get_inbound_limit(&DEST_CHAIN), Some(expected));
    assert_eq!(client.get_inbound_capacity(&DEST_CHAIN), Some(expected));
}

/// Every limit write emits the old and new limit in token units, as stored:
/// the dust below 8 decimals is dropped.
#[test]
fn limit_updates_emit_token_units() {
    let env = Env::default();
    env.mock_all_auths();
    let token = env.register(MockToken, (18u32,));
    let scale = 10_000_000_000; // 18 to 8 decimals
    let (_, client) =
        setup_manager_with_token(&env, Mode::Locking, OUR_CHAIN, 3 * scale + 1, 3600, &token);
    assert_eq!(
        env.events().all().filter_by_contract(&client.address),
        std::vec![OutboundTransferLimitUpdated {
            old_limit: 0,
            new_limit: 3 * scale
        }
        .to_xdr(&env, &client.address)]
    );

    client.set_outbound_limit(&(5 * scale + 1));
    assert_eq!(
        env.events().all().filter_by_contract(&client.address),
        std::vec![OutboundTransferLimitUpdated {
            old_limit: 3 * scale,
            new_limit: 5 * scale
        }
        .to_xdr(&env, &client.address)]
    );

    let peer = BytesN::from_array(&env, &[0xAA; 32]);
    client.set_peer(&DEST_CHAIN, &peer, &8, &(7 * scale + 1));
    assert_eq!(
        env.events().all().filter_by_contract(&client.address),
        std::vec![
            InboundTransferLimitUpdated {
                chain_id: DEST_CHAIN,
                old_limit: 0,
                new_limit: 7 * scale,
            }
            .to_xdr(&env, &client.address),
            PeerUpdated {
                chain_id: DEST_CHAIN,
                old_peer_contract: BytesN::from_array(&env, &[0u8; 32]),
                old_peer_decimals: 0,
                peer_contract: peer,
                peer_decimals: 8,
            }
            .to_xdr(&env, &client.address),
        ]
    );

    client.set_inbound_limit(&DEST_CHAIN, &(2 * scale + 1));
    assert_eq!(
        env.events().all().filter_by_contract(&client.address),
        std::vec![InboundTransferLimitUpdated {
            chain_id: DEST_CHAIN,
            old_limit: 7 * scale,
            new_limit: 2 * scale,
        }
        .to_xdr(&env, &client.address)]
    );
}

/// On a token with at most 8 decimals nothing is trimmed, so a limit reads
/// back exactly.
#[test]
fn limits_round_trip_on_seven_decimal_token() {
    let env = Env::default();
    env.mock_all_auths();
    let (_, _, client) = setup_manager(&env, Mode::Locking, OUR_CHAIN, 1_234_567, 3600);
    assert_eq!(client.get_outbound_limit(), 1_234_567);

    client.set_peer(
        &DEST_CHAIN,
        &BytesN::from_array(&env, &[0xAA; 32]),
        &7,
        &7_654_321,
    );
    client.set_inbound_limit(&DEST_CHAIN, &7_654_323);
    assert_eq!(client.get_inbound_limit(&DEST_CHAIN), Some(7_654_323));
}

/// A negative limit, or one that does not fit a `u64` once trimmed, fails
/// with `InvalidLimit` on every setter.
#[test]
fn limits_reject_negative_and_overflowing_values() {
    let env = Env::default();
    env.mock_all_auths();
    let token = env.register(MockToken, (18u32,));
    let (_, client) = setup_manager_with_token(&env, Mode::Locking, OUR_CHAIN, 0, 3600, &token);
    let peer = BytesN::from_array(&env, &[0xAA; 32]);
    client.set_peer(&DEST_CHAIN, &peer, &8, &0);
    // Trims to `u64::MAX + 1` at 8 decimals.
    let overflow = (i128::from(u64::MAX) + 1) * 10_000_000_000;

    for limit in [-1, overflow] {
        assert_eq!(
            client.try_set_outbound_limit(&limit),
            Err(Ok(NttManagerError::InvalidLimit))
        );
        assert_eq!(
            client.try_set_peer(&DEST_CHAIN, &peer, &8, &limit),
            Err(Ok(NttManagerError::InvalidLimit))
        );
        assert_eq!(
            client.try_set_inbound_limit(&DEST_CHAIN, &limit),
            Err(Ok(NttManagerError::InvalidLimit))
        );
    }
}

/// A negative outbound limit fails the deploy with `InvalidLimit`.
#[test]
#[should_panic(expected = "Error(Contract, #86)")]
fn constructor_rejects_negative_outbound_limit() {
    let env = Env::default();
    setup_manager(&env, Mode::Locking, OUR_CHAIN, -1, 3600);
}
