//! Guarded producer task ownership shared by streaming test harnesses.
//!
//! Producer tasks spawned by response handlers are retained in
//! [`ProducerHandles`] so a test can join them on success or abort and await
//! them when its body fails.

use std::{
    panic::{AssertUnwindSafe, resume_unwind},
    sync::{Arc, Mutex, PoisonError},
};

use futures::FutureExt;
use tokio::task::JoinHandle;
use wireframe::test_helpers::ServerTaskGuard;
use wireframe_testing::{TestError, TestResult};

/// Spawned producer tasks retained so tests can await them.
pub(crate) type ProducerHandles = Arc<Mutex<Vec<ServerTaskGuard<()>>>>;

/// Retain a freshly spawned producer task, guarding it immediately.
pub(crate) fn retain_producer(producers: &ProducerHandles, producer: JoinHandle<()>) {
    producers
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(ServerTaskGuard::new(producer));
}

/// Await every producer task the handler spawned.
pub(crate) async fn join_producers(producers: &ProducerHandles) -> TestResult {
    let handles: Vec<ServerTaskGuard<()>> = producers
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .drain(..)
        .collect();
    let mut failure = None;
    for handle in handles {
        if let Err(error) = handle.join().await {
            failure.get_or_insert_with(|| TestError::Msg(format!("producer task failed: {error}")));
        }
    }
    failure.map_or(Ok(()), Err)
}

/// Run `body` under guarded producer ownership.
///
/// On success every retained producer is joined and its join error surfaced.
/// A body error or panic aborts and awaits the remaining producers first.
///
/// # Errors
///
/// Returns the body's error, or a producer task's join failure after a clean
/// body.
///
/// # Panics
///
/// Resumes the body's panic after the producers have been aborted and awaited.
pub(crate) async fn run_with_producers<R, F>(producers: ProducerHandles, body: F) -> TestResult<R>
where
    F: AsyncFnOnce(&ProducerHandles) -> TestResult<R>,
{
    let result = AssertUnwindSafe(async { body(&producers).await })
        .catch_unwind()
        .await;
    match result {
        Ok(Ok(value)) => {
            join_producers(&producers).await?;
            Ok(value)
        }
        Ok(Err(error)) => {
            let _cleanup = abort_producers(&producers).await;
            Err(error)
        }
        Err(payload) => {
            let _cleanup = abort_producers(&producers).await;
            resume_unwind(payload);
        }
    }
}

/// Abort and await every producer task still retained.
pub(crate) async fn abort_producers(producers: &ProducerHandles) -> TestResult {
    let handles: Vec<ServerTaskGuard<()>> = producers
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .drain(..)
        .collect();
    let mut failure = None;
    for handle in handles {
        if let Err(error) = handle.abort_and_join().await {
            failure.get_or_insert_with(|| TestError::Msg(format!("producer task failed: {error}")));
        }
    }
    failure.map_or(Ok(()), Err)
}
