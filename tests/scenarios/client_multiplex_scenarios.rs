//! Scenario tests for multiplexed client behaviours.

use rstest_bdd_macros::scenario;
use wireframe_testing::TestError;

use crate::fixtures::client_multiplex::*;

#[scenario(
    path = "tests/features/client_multiplex.feature",
    name = "Replies arriving in reverse order resolve to their own waiters"
)]
fn reverse_order_replies(
    client_multiplex_world: Result<ClientMultiplexWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}

#[scenario(
    path = "tests/features/client_multiplex.feature",
    name = "Dropping one waiter does not strand the other"
)]
fn dropped_waiter(
    client_multiplex_world: Result<ClientMultiplexWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}

#[scenario(
    path = "tests/features/client_multiplex.feature",
    name = "Closing a session settles every waiter"
)]
fn close_settles(
    client_multiplex_world: Result<ClientMultiplexWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}

#[scenario(
    path = "tests/features/client_multiplex.feature",
    name = "A full session rejects another request"
)]
fn pending_limit(
    client_multiplex_world: Result<ClientMultiplexWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}
