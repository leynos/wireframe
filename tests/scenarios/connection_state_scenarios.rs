//! Scenario tests for per-connection state in handlers.

use rstest_bdd_macros::scenario;
use wireframe_testing::TestError;

use crate::fixtures::connection_state::*;

#[scenario(
    path = "tests/features/connection_state.feature",
    name = "concurrent connections keep separate sessions"
)]
fn concurrent_sessions(
    connection_state_world: Result<ConnectionStateWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}

#[scenario(
    path = "tests/features/connection_state.feature",
    name = "teardown receives the session its handlers changed"
)]
fn teardown_receives_session(
    connection_state_world: Result<ConnectionStateWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}
