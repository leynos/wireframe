//! Scenario tests for wireframe client preamble behaviours.

use rstest_bdd_macros::scenario;
use wireframe_testing::TestError;

use crate::fixtures::client_preamble::*;

#[scenario(
    path = "tests/features/client_preamble.feature",
    name = "Client sends preamble and server acknowledges"
)]
fn client_preamble_send_and_ack(
    client_preamble_world: Result<ClientPreambleWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}

#[scenario(
    path = "tests/features/client_preamble.feature",
    name = "Client receives server acknowledgement in success callback"
)]
fn client_preamble_receives_ack(
    client_preamble_world: Result<ClientPreambleWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}

#[scenario(
    path = "tests/features/client_preamble.feature",
    name = "Client preamble timeout triggers failure callback"
)]
fn client_preamble_timeout_failure(
    client_preamble_world: Result<ClientPreambleWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}

#[scenario(
    path = "tests/features/client_preamble.feature",
    name = "Client without preamble connects normally"
)]
fn client_preamble_no_preamble(
    client_preamble_world: Result<ClientPreambleWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}

#[scenario(
    path = "tests/features/client_preamble.feature",
    name = "Client reports invalid preamble acknowledgement bytes as a read error"
)]
fn client_preamble_invalid_acknowledgement(
    client_preamble_world: Result<ClientPreambleWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}

#[scenario(
    path = "tests/features/client_preamble.feature",
    name = "Client reports a protocol rejection as a typed error"
)]
fn client_preamble_protocol_rejection(
    client_preamble_world: Result<ClientPreambleWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}
