//! Guarded scenario runner for pooled-client BDD fixtures.
//!
//! Each scenario runs on a short-lived runtime and leaves its pooled server in
//! the world for a later assertion step to inspect. That step only reads the
//! server's counters, so the scenario itself must stop and await the server
//! while its runtime is still alive.

use std::{
    future::Future,
    panic::{AssertUnwindSafe, resume_unwind},
    time::Duration,
};

use futures::FutureExt;
use wireframe::test_helpers::PoolTestServer;
use wireframe_testing::TestResult;

/// A pooled-client world that owns an optional test server.
pub(crate) trait HasPoolServer {
    /// Borrow the world's pooled server slot.
    fn server_mut(&mut self) -> &mut Option<PoolTestServer>;
}

/// Run `body`, then stop and await the world's pooled server.
///
/// The body owns the client work. Its error or panic takes precedence, but the
/// server is shut down first, so no connection or accept task outlives the
/// scenario's runtime.
///
/// # Errors
///
/// Returns the body's error, or the accept loop's join error when the body
/// succeeded.
///
/// # Panics
///
/// Resumes the body's panic after the server has been shut down and joined.
pub(crate) async fn run_guarded_scenario<W, F>(world: &mut W, body: F) -> TestResult
where
    W: HasPoolServer,
    F: AsyncFnOnce(&mut W) -> TestResult,
{
    let result = AssertUnwindSafe(async { body(world).await })
        .catch_unwind()
        .await;
    let shutdown = match world.server_mut().as_mut() {
        Some(server) => server.shutdown().await,
        None => Ok(()),
    };
    match result {
        Ok(body_result) => {
            body_result?;
            shutdown?;
            Ok(())
        }
        Err(payload) => {
            let _cleanup = shutdown;
            resume_unwind(payload);
        }
    }
}

/// Shut down any previous server before installing `server`.
///
/// # Errors
///
/// Returns the previous accept loop's join error if it panicked.
pub(crate) async fn replace_pool_server(
    slot: &mut Option<PoolTestServer>,
    mut server: PoolTestServer,
) -> TestResult {
    if let Some(mut previous) = slot.take()
        && let Err(error) = previous.shutdown().await
    {
        let _cleanup = server.shutdown().await;
        return Err(error.into());
    }
    *slot = Some(server);
    Ok(())
}

/// Abort a pooled call task and confirm it stopped through cancellation.
///
/// A call that finishes instead of unwinding at the abort point means the
/// cancellation contract is broken, so both outcomes are reported as errors.
pub(crate) async fn abort_unfinished_call<T>(
    mut task: tokio::task::JoinHandle<T>,
    grace: Duration,
) -> TestResult {
    task.abort();
    let outcome = match tokio::time::timeout(grace, &mut task).await {
        Ok(outcome) => outcome,
        Err(error) => {
            let _termination = task.await;
            return Err(error.into());
        }
    };
    let Err(error) = outcome else {
        return Err("cancelled pooled call completed instead of stopping".into());
    };
    if !error.is_cancelled() {
        return Err("expected the pooled call task to be cancelled".into());
    }
    Ok(())
}

/// Wait for readiness, then cancel and reap the call on success, error or panic.
pub(crate) async fn cancel_call_after<T>(
    task: tokio::task::JoinHandle<T>,
    grace: Duration,
    ready: impl Future<Output = TestResult>,
) -> TestResult {
    let readiness = AssertUnwindSafe(ready).catch_unwind().await;
    let cleanup = abort_unfinished_call(task, grace).await;
    match readiness {
        Ok(result) => {
            result?;
            cleanup
        }
        Err(payload) => {
            let _cleanup = cleanup;
            resume_unwind(payload);
        }
    }
}

#[cfg(test)]
#[path = "pool_call_cleanup_tests.rs"]
mod pool_call_cleanup_tests;
