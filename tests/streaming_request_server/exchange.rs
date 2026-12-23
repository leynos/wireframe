//! Guarded exchange helper for streaming request-body tests.

use std::panic::{AssertUnwindSafe, resume_unwind};

use futures::FutureExt;
use wireframe::test_helpers::ServerTaskGuard;
use wireframe_testing::TestResult;

/// Run `body` with a guarded exchange task.
///
/// If `body` succeeds it must consume the task, usually through
/// [`ServerTaskGuard::join_within`]. If it returns an error or panics first,
/// the task is aborted and awaited before the outcome propagates.
pub(crate) async fn with_guarded_exchange<R>(
    exchange: ServerTaskGuard<TestResult<Vec<u8>>>,
    body: impl AsyncFnOnce(&mut Option<ServerTaskGuard<TestResult<Vec<u8>>>>) -> TestResult<R>,
) -> TestResult<R> {
    let mut exchange_slot = Some(exchange);
    let result = AssertUnwindSafe(async { body(&mut exchange_slot).await })
        .catch_unwind()
        .await;
    let cleanup = match exchange_slot.take() {
        Some(task) => Some(task.abort_and_join().await),
        None => None,
    };
    match result {
        Ok(Err(error)) => Err(error),
        Ok(Ok(value)) => match cleanup {
            Some(Err(error)) => Err(format!("exchange task panicked: {error}").into()),
            Some(Ok(Some(Err(error)))) => Err(error),
            _ => Ok(value),
        },
        Err(payload) => resume_unwind(payload),
    }
}

#[cfg(test)]
#[path = "exchange_tests.rs"]
mod tests;
