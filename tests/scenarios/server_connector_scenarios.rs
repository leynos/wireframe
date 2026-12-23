//! Scenario bindings for the caller-supplied connector feature.
//!
//! Each `#[scenario]` function joins one Gherkin scenario in
//! `tests/features/server_connector.feature` to the steps in
//! `tests/steps/server_connector_steps.rs`, which drive the
//! `ServerConnectorWorld` fixture. This module is the behavioural layer over
//! the public `spawn_wireframe_server_and_connect` helper; the integration and
//! unit tests cover the same contract without Gherkin.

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
