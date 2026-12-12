//! Step definitions for per-connection state behavioural tests.
//!
//! Steps are synchronous and use the scenario world's shared Tokio runtime to
//! keep its server task alive across step boundaries.

use rstest_bdd_macros::{given, then, when};

use crate::fixtures::connection_state::{ConnectionStateWorld, TestResult};

#[given("a wireframe server that keeps a session for each connection")]
fn start_server(connection_state_world: &mut ConnectionStateWorld) -> TestResult {
    let runtime = connection_state_world.handle();
    runtime.block_on(connection_state_world.start_server())
}

#[when("alice and bob log in on separate connections")]
fn log_in_concurrently(connection_state_world: &mut ConnectionStateWorld) -> TestResult {
    let runtime = connection_state_world.handle();
    runtime.block_on(connection_state_world.log_in_concurrently("alice", "bob"))
}

#[when("carol logs in, asks who she is, and disconnects")]
fn run_one_session(connection_state_world: &mut ConnectionStateWorld) -> TestResult {
    let runtime = connection_state_world.handle();
    runtime.block_on(connection_state_world.run_one_session("carol"))
}

#[then("each client is told its own name by every kind of route")]
fn own_names(connection_state_world: &mut ConnectionStateWorld) -> TestResult {
    connection_state_world.check_own_names()
}

#[then("each client is told its own peer address")]
fn own_peers(connection_state_world: &mut ConnectionStateWorld) -> TestResult {
    connection_state_world.check_own_peers()
}

#[then("the two connections report different identifiers")]
fn distinct_identifiers(connection_state_world: &mut ConnectionStateWorld) -> TestResult {
    connection_state_world.check_distinct_identifiers()
}

#[then("teardown receives one session named carol")]
fn torn_down_name(connection_state_world: &mut ConnectionStateWorld) -> TestResult {
    connection_state_world.check_torn_down_name("carol")
}

#[then("that session counted two requests through the middleware")]
fn request_count(connection_state_world: &mut ConnectionStateWorld) -> TestResult {
    connection_state_world.check_request_count(2)
}

#[then("that session was built from the connection's published identity")]
fn setup_identity(connection_state_world: &mut ConnectionStateWorld) -> TestResult {
    connection_state_world.check_setup_identity()
}
