//! Queued outbound transfer can be cancelled by the sender, fully refunding the queued amount.

use integration_tests::deploy::{Stack, StackOptions};
use integration_tests::TestContext;

use crate::common::{DUMMY_RECIPIENT, PEER_ADDR, PEER_CHAIN};

const SUPPLY: i128 = 1_000;
const OUTBOUND_LIMIT: i128 = 100;
const QUEUED_AMOUNT: i128 = 150;

struct Fixture {
    ctx: TestContext,
    stack: Stack,
}

fn setup() -> Fixture {
    let ctx = TestContext::from_env();
    let stack = Stack::deploy(
        &ctx,
        &StackOptions {
            token_decimals: 8,
            outbound_limit: OUTBOUND_LIMIT,
            rate_limit_duration: 300,
            ..Default::default()
        },
    );
    stack.register_transceiver(&ctx);
    stack.register_peer(&ctx, PEER_CHAIN, &PEER_ADDR, 8, u64::MAX.into());
    stack.mint_to(&ctx, &ctx.admin_address, SUPPLY);
    Fixture { ctx, stack }
}

/// Catches: cancel path orphaning the sender's tokens in the manager —
/// would mean queued transfers can never be reclaimed, only released after
/// the window expires.
#[test]
#[ignore]
fn cancel_queued_outbound_refunds_sender_in_full() {
    let f = setup();

    let queued = f
        .stack
        .transfer(&f.ctx, QUEUED_AMOUNT, PEER_CHAIN, &DUMMY_RECIPIENT, true);
    assert!(
        queued["queued"].as_bool().unwrap_or(false),
        "transfer over capacity should report queued=true"
    );
    let id = queued["queue_id"]
        .as_u64()
        .expect("queued transfer returns its queue id");

    let after_queue = f.stack.token_balance(&f.ctx, &f.ctx.admin_address);
    assert_eq!(after_queue, SUPPLY - QUEUED_AMOUNT);

    f.stack.cancel_queued_transfer(&f.ctx, id);

    let after_cancel = f.stack.token_balance(&f.ctx, &f.ctx.admin_address);
    assert_eq!(
        after_cancel, SUPPLY,
        "cancel must refund the full queued amount"
    );

    let queue_item = f.stack.outbound_queue_item(&f.ctx, id);
    assert!(queue_item.is_null(), "cancelled entry must be removed");
}
