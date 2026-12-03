//! Scenario tests for caller-supplied connector behaviour.

use rstest_bdd_macros::scenario;
use wireframe_testing::TestError;

use crate::fixtures::server_connector::{ServerConnectorWorld, server_connector_world};

#[scenario(
    path = "tests/features/server_connector.feature",
    name = "A versioned client exchanges a tagged reply"
)]
fn server_connector_versioned_exchange(
    server_connector_world: Result<ServerConnectorWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}

#[scenario(
    path = "tests/features/server_connector.feature",
    name = "A connector rejects the handshake"
)]
fn server_connector_rejected_handshake(
    server_connector_world: Result<ServerConnectorWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}
