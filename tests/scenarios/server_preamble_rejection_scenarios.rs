//! Real TCP scenarios for reason-dependent replies and typed read deadlines.

use rstest_bdd_macros::scenario;

use crate::fixtures::server_preamble_rejection::{
    ServerPreambleRejectionWorld,
    server_preamble_rejection_world,
};

#[scenario(
    path = "tests/features/server_preamble_rejection.feature",
    name = "Wrong magic closes without a reply"
)]
#[tokio::test(flavor = "current_thread")]
async fn wrong_magic(server_preamble_rejection_world: ServerPreambleRejectionWorld) {
    let _ = server_preamble_rejection_world;
}

#[scenario(
    path = "tests/features/server_preamble_rejection.feature",
    name = "Unsupported version receives reply A"
)]
#[tokio::test(flavor = "current_thread")]
async fn unsupported_version(server_preamble_rejection_world: ServerPreambleRejectionWorld) {
    let _ = server_preamble_rejection_world;
}

#[scenario(
    path = "tests/features/server_preamble_rejection.feature",
    name = "Missing capability receives reply B"
)]
#[tokio::test(flavor = "current_thread")]
async fn missing_capability(server_preamble_rejection_world: ServerPreambleRejectionWorld) {
    let _ = server_preamble_rejection_world;
}

#[scenario(
    path = "tests/features/server_preamble_rejection.feature",
    name = "A read deadline receives a typed timeout"
)]
#[tokio::test(flavor = "current_thread")]
async fn timeout(server_preamble_rejection_world: ServerPreambleRejectionWorld) {
    let _ = server_preamble_rejection_world;
}
