//! Async steps observing typed preamble rejection replies over real TCP.

use rstest_bdd_macros::{given, then, when};

use crate::fixtures::server_preamble_rejection::{
    Reason,
    ServerPreambleRejectionWorld,
    TestResult,
};

#[given("a Wireframe server with typed preamble rejection replies")]
async fn start_typed_server(
    server_preamble_rejection_world: &mut ServerPreambleRejectionWorld,
) -> TestResult {
    server_preamble_rejection_world.start().await
}

#[when("the typed preamble peer sends wrong magic")]
async fn wrong_magic(
    server_preamble_rejection_world: &mut ServerPreambleRejectionWorld,
) -> TestResult {
    server_preamble_rejection_world.exchange(Some(0)).await
}

#[when("the typed preamble peer sends an unsupported version")]
async fn unsupported_version(
    server_preamble_rejection_world: &mut ServerPreambleRejectionWorld,
) -> TestResult {
    server_preamble_rejection_world.exchange(Some(1)).await
}

#[when("the typed preamble peer omits a required capability")]
async fn missing_capability(
    server_preamble_rejection_world: &mut ServerPreambleRejectionWorld,
) -> TestResult {
    server_preamble_rejection_world.exchange(Some(2)).await
}

#[when("the typed preamble peer waits without sending bytes")]
async fn wait_for_deadline(
    server_preamble_rejection_world: &mut ServerPreambleRejectionWorld,
) -> TestResult {
    server_preamble_rejection_world.exchange(None).await
}

#[then("the typed preamble peer receives no reply")]
fn no_reply(server_preamble_rejection_world: &ServerPreambleRejectionWorld) -> TestResult {
    server_preamble_rejection_world.verify_reply(b"")
}

#[then("the typed preamble peer receives reply {reply:string}")]
fn reply(
    server_preamble_rejection_world: &ServerPreambleRejectionWorld,
    reply: String,
) -> TestResult {
    server_preamble_rejection_world.verify_reply(reply.as_bytes())
}

#[then("the callback observes the wrong magic reason")]
fn wrong_magic_reason(
    server_preamble_rejection_world: &ServerPreambleRejectionWorld,
) -> TestResult {
    server_preamble_rejection_world.verify_reason(Reason::WrongMagic)
}

#[then("the callback observes the unsupported version reason")]
fn unsupported_version_reason(
    server_preamble_rejection_world: &ServerPreambleRejectionWorld,
) -> TestResult {
    server_preamble_rejection_world.verify_reason(Reason::UnsupportedVersion)
}

#[then("the callback observes the missing capability reason")]
fn missing_capability_reason(
    server_preamble_rejection_world: &ServerPreambleRejectionWorld,
) -> TestResult {
    server_preamble_rejection_world.verify_reason(Reason::MissingCapability)
}

#[then("the callback observes a typed read timeout")]
fn timed_out(server_preamble_rejection_world: &ServerPreambleRejectionWorld) -> TestResult {
    server_preamble_rejection_world.verify_timeout()
}

#[then("the typed rejection runs once without application setup")]
async fn no_dispatch(
    server_preamble_rejection_world: &mut ServerPreambleRejectionWorld,
) -> TestResult {
    server_preamble_rejection_world.finish().await
}
