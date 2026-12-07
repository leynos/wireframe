//! Step definitions for the caller-supplied connector feature.
//!
//! Each step maps one Given, When or Then line in
//! `tests/features/server_connector.feature` onto the `ServerConnectorWorld`
//! fixture, which owns the server, the connector and its observations. The
//! `#[scenario]` bindings in `tests/scenarios/server_connector_scenarios.rs`
//! register these steps; they are fallible so a failed step reports the harness
//! error rather than panicking inside the scenario runner.

use rstest_bdd_macros::{given, then, when};

use crate::fixtures::server_connector::{
    ACCEPTED_VERSION,
    REJECTED_VERSION,
    ServerConnectorWorld,
    TestResult,
};

#[given("a loopback server with a typed login hook and a tagging codec")]
fn given_login_server(server_connector_world: &mut ServerConnectorWorld) {
    server_connector_world.configure_server(ACCEPTED_VERSION);
}

#[given("a ready server whose handshake the client will reject")]
fn given_rejecting_server(server_connector_world: &mut ServerConnectorWorld) {
    server_connector_world.configure_server(REJECTED_VERSION);
}

#[when("the caller's connector logs in and sends a framed request")]
fn when_connector_logs_in_and_requests(
    server_connector_world: &mut ServerConnectorWorld,
) -> TestResult {
    server_connector_world.run_connector(true)
}

#[when("the connector reports its handshake error")]
fn when_connector_reports_handshake_error(
    server_connector_world: &mut ServerConnectorWorld,
) -> TestResult {
    server_connector_world.run_connector(false)
}

#[then("the client observes the negotiated version and the tagged routed reply")]
fn then_exchange_observed(server_connector_world: &mut ServerConnectorWorld) -> TestResult {
    server_connector_world.assert_exchange()
}

#[then("the caller can close the client and drain the server")]
fn then_close_and_drain(server_connector_world: &mut ServerConnectorWorld) -> TestResult {
    server_connector_world.close_and_drain()
}

#[then("the caller receives the original connector failure")]
fn then_original_failure(server_connector_world: &mut ServerConnectorWorld) -> TestResult {
    server_connector_world.assert_handshake_failure()
}

#[then("the captured server address refuses new connections")]
fn then_address_refused(server_connector_world: &mut ServerConnectorWorld) -> TestResult {
    server_connector_world.assert_captured_address_refused()
}
