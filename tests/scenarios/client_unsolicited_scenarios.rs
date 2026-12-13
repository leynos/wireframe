//! Scenario tests for routed client behaviours.

use rstest_bdd_macros::scenario;
use wireframe_testing::TestError;

use crate::fixtures::client_unsolicited::{ClientUnsolicitedWorld, client_unsolicited_world};

#[scenario(
    path = "tests/features/client_unsolicited.feature",
    name = "A routed call returns its reply after a push"
)]
fn routed_call_after_push(
    client_unsolicited_world: Result<ClientUnsolicitedWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}

#[scenario(
    path = "tests/features/client_unsolicited.feature",
    name = "A routed stream keeps a push in arrival order"
)]
fn routed_stream_arrival_order(
    client_unsolicited_world: Result<ClientUnsolicitedWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}

#[scenario(
    path = "tests/features/client_unsolicited.feature",
    name = "An overflowing routed call retains the rejected frame"
)]
fn routed_call_overflow(
    client_unsolicited_world: Result<ClientUnsolicitedWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}

#[scenario(
    path = "tests/features/client_unsolicited.feature",
    name = "A routed call with a closed sink reports the loss"
)]
fn routed_call_closed_sink(
    client_unsolicited_world: Result<ClientUnsolicitedWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}
