//! Await pair shutdown after every client-body outcome.

use std::panic::{AssertUnwindSafe, resume_unwind};

use futures::FutureExt;
use wireframe_testing::{TestResult, WireframePair};

/// Run a body, then observe the pair's existing unbounded shutdown contract.
///
/// The callback is invoked inside the caught future so both future creation
/// and polling panics await cleanup before propagation.
///
/// # Errors
///
/// Returns the body error, or the shutdown error when the body succeeded.
///
/// # Panics
///
/// Resumes the body panic after awaiting pair shutdown.
pub(crate) async fn run_pair<R>(
    mut pair: WireframePair,
    body: impl AsyncFnOnce(&mut WireframePair) -> TestResult<R>,
) -> TestResult<R> {
    let outcome = AssertUnwindSafe(async { body(&mut pair).await })
        .catch_unwind()
        .await;
    let shutdown = pair.shutdown().await;
    match outcome {
        Ok(Ok(value)) => {
            shutdown?;
            Ok(value)
        }
        Ok(Err(error)) => {
            let _cleanup = shutdown;
            Err(error)
        }
        Err(payload) => {
            let _cleanup = shutdown;
            resume_unwind(payload)
        }
    }
}
