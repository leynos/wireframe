//! A discarded `JoinOutcome` must be rejected.
//!
//! `join_within` returns an outcome whose `#[must_use]` attribute forces a
//! caller to inspect whether the server finished, failed, or timed out.
#![deny(unused_must_use)]

use std::time::Duration;

use wireframe::test_helpers::ServerTaskGuard;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let guard = ServerTaskGuard::new(tokio::spawn(async { 7_u32 }));
    guard.join_within(Duration::from_secs(1)).await;
}
