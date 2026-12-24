//! `JoinOutcome` can be inspected without triggering `unused_must_use`.
use std::time::Duration;

use wireframe::test_helpers::{JoinOutcome, ServerTaskGuard};

fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async {
        let guard = ServerTaskGuard::new(tokio::spawn(async { 7_u32 }));
        match guard.join_within(Duration::from_secs(1)).await {
            JoinOutcome::Finished(7) => Ok(()),
            JoinOutcome::Finished(other) => {
                Err(format!("unexpected server value {other}").into())
            }
            JoinOutcome::Failed(error) => Err(error.into()),
            JoinOutcome::TimedOut => Err("the finished server unexpectedly timed out".into()),
        }
    })
}
