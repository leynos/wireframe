//! Step definitions for multiplexed client behavioural tests.

use rstest_bdd_macros::{given, then, when};

use crate::fixtures::client_multiplex::{ClientMultiplexWorld, TestResult};

#[given("a multiplexed session with pending limit {limit:usize}")]
fn given_pending_limit(client_multiplex_world: &mut ClientMultiplexWorld, limit: usize) {
    client_multiplex_world.set_pending_limit(limit);
}

#[when("two requests are issued and answered in reverse order")]
fn when_reverse_order(client_multiplex_world: &mut ClientMultiplexWorld) -> TestResult {
    client_multiplex_world.issue_reverse_order()
}

#[then("each request resolves to its own reply")]
fn then_each_resolves(client_multiplex_world: &mut ClientMultiplexWorld) -> TestResult {
    client_multiplex_world.verify_reverse_order()
}

#[when("two requests are issued and one waiter is dropped")]
fn when_waiter_dropped(client_multiplex_world: &mut ClientMultiplexWorld) -> TestResult {
    client_multiplex_world.issue_with_dropped_waiter()
}

#[then("the surviving request resolves to its own reply")]
fn then_survivor_resolves(client_multiplex_world: &mut ClientMultiplexWorld) -> TestResult {
    client_multiplex_world.verify_survivor()
}

#[then("the abandoned key is retained until its reply arrives")]
fn then_abandoned_retained(client_multiplex_world: &mut ClientMultiplexWorld) -> TestResult {
    client_multiplex_world.verify_abandoned_retained()
}

#[when("two requests are issued and the session is closed")]
fn when_session_closed(client_multiplex_world: &mut ClientMultiplexWorld) -> TestResult {
    client_multiplex_world.issue_and_close()
}

#[then("both requests fail with a session-closed error")]
fn then_both_session_closed(client_multiplex_world: &mut ClientMultiplexWorld) -> TestResult {
    client_multiplex_world.verify_close_settled()
}

#[when("a request is outstanding and a second request is attempted")]
fn when_over_limit(client_multiplex_world: &mut ClientMultiplexWorld) -> TestResult {
    client_multiplex_world.issue_over_limit()
}

#[then("the second request is rejected at the pending limit")]
fn then_limit_rejected(client_multiplex_world: &mut ClientMultiplexWorld) -> TestResult {
    client_multiplex_world.verify_limit_rejected()
}

#[then("closing the session settles the first request")]
fn then_first_settled(client_multiplex_world: &mut ClientMultiplexWorld) -> TestResult {
    client_multiplex_world.verify_first_settled()
}
