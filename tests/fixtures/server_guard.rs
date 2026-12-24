//! Shared guarded-task helpers for behavioural fixtures.
//!
//! Fixtures that spawn a server connection task store a
//! [`ServerTaskGuard`] in the world and join it from their assertion steps.
//! The helpers here keep the bounded join and teardown fallback identical so
//! each fixture cannot drift into dropping a handle unawaited.

use std::{io, time::Duration};

use tokio::task::JoinHandle;
use wireframe::test_helpers::{JoinOutcome, ServerTaskGuard};
use wireframe_testing::TestResult;

/// Upper bound for a fixture's bounded server join.
pub(crate) const STEP_TIMEOUT: Duration = Duration::from_secs(2);

/// Guarded server connection task stored by a fixture world.
pub(crate) type ConnectionGuard = ServerTaskGuard<io::Result<()>>;

/// Take ownership of a freshly spawned server connection task.
pub(crate) fn guard_connection(handle: JoinHandle<io::Result<()>>) -> ConnectionGuard {
    ServerTaskGuard::new(handle)
}

/// Join a guarded connection within `bound`, preserving its I/O result.
///
/// The elapsed path has already aborted and awaited the task.
///
/// # Errors
///
/// Returns an error when the task panicked or exceeded `bound`.
pub(crate) async fn join_connection(
    guard: ConnectionGuard,
    bound: Duration,
) -> TestResult<io::Result<()>> {
    join_task_within(guard, bound).await
}

/// Await any fixture task under the shared natural-completion bound.
///
/// # Errors
///
/// Reports a task panic or timeout after cancellation has been reaped. The
/// task's own output remains unchanged, including any inner server error.
pub(crate) async fn join_task<T>(guard: ServerTaskGuard<T>) -> TestResult<T> {
    join_task_within(guard, STEP_TIMEOUT).await
}

/// Preserve a task's output while sharing bounded-join outcome classification.
async fn join_task_within<T>(guard: ServerTaskGuard<T>, bound: Duration) -> TestResult<T> {
    match guard.join_within(bound).await {
        JoinOutcome::Finished(result) => Ok(result),
        JoinOutcome::Failed(error) => Err(format!("server task panicked: {error}").into()),
        JoinOutcome::TimedOut => Err("server task did not complete within timeout".into()),
    }
}

/// Stop and await any connection task the world already owns.
///
/// A start step called again in the same world must reap the previous task,
/// because overwriting its slot would only abort it on drop.
///
/// # Errors
///
/// Returns an error if the previous connection task panicked.
pub(crate) async fn reap_connection(slot: &mut Option<ConnectionGuard>) -> TestResult {
    let Some(guard) = slot.take() else {
        return Ok(());
    };
    match guard.abort_and_join().await {
        Ok(Some(Err(error))) => Err(format!("previous server task failed: {error}").into()),
        Ok(_) => Ok(()),
        Err(error) => Err(format!("previous server task panicked: {error}").into()),
    }
}

/// Abort and await a guarded connection during fixture teardown.
///
/// A world whose steps return early never reaches its explicit join, so `Drop`
/// calls this to stop the task and wait for it before the runtime goes away.
pub(crate) fn abort_connection(
    runtime: Option<&tokio::runtime::Runtime>,
    guard: Option<ConnectionGuard>,
) {
    let Some(connection) = guard else { return };
    if let Some(runtime_handle) = runtime {
        let _cleanup = runtime_handle.block_on(connection.abort_and_join());
    }
}

#[cfg(test)]
#[path = "bounded_server_join_tests.rs"]
mod tests;
