//! Retain a test operation's outcome across observation and watchdog failures.
//!
//! Callers execute settlement inside an owned `test_runtime` deadline. The
//! inner watchdog allows cooperative cleanup until that independent deadline
//! stops the operation and reaps its runtime tasks.

use std::{future::Future, pin::Pin, time::Duration};

use super::TestResult;

#[path = "test_runtime.rs"]
pub(crate) mod test_runtime;

/// One pinned operation, with an owned result once observation sees readiness.
pub(super) struct Attempt<F: Future> {
    future: Pin<Box<F>>,
    outcome: Option<F::Output>,
}

impl<F: Future> Attempt<F> {
    /// Retain the operation before any fallible test observations.
    pub(super) fn new(future: F) -> Self {
        Self {
            future: Box::pin(future),
            outcome: None,
        }
    }

    /// Wait for readiness while retaining its output for subsequent cleanup.
    pub(super) async fn ready(&mut self) {
        if self.outcome.is_none() {
            self.outcome = Some(self.future.as_mut().await);
        }
    }

    /// Poll once without discarding a ready output or repolling a completed future.
    pub(super) async fn poll_ready(&mut self) -> bool {
        futures::poll!(std::pin::pin!(self.ready())).is_ready()
    }

    /// Settle the retained operation, releasing parked work on watchdog expiry.
    pub(super) async fn finish(
        mut self,
        bound: Duration,
        release: impl FnOnce(),
    ) -> (F::Output, TestResult) {
        if let Some(outcome) = self.outcome.take() {
            return (outcome, Ok(()));
        }
        if let Ok(outcome) = tokio::time::timeout(bound, self.future.as_mut()).await {
            (outcome, Ok(()))
        } else {
            release();
            (
                self.future.await,
                Err("the test operation exceeded its watchdog".into()),
            )
        }
    }
}

#[test]
fn a_watchdog_expiry_waits_for_operation_completion() {
    test_runtime::run(
        async move {
            let release = tokio::sync::Notify::new();
            let (completed, mut completion) = tokio::sync::oneshot::channel();
            let mut attempt = Attempt::new(async {
                release.notified().await;
                let _sent = completed.send(());
            });
            assert!(!attempt.poll_ready().await, "the operation must be parked");
            let ((), watchdog) = attempt
                .finish(Duration::ZERO, || release.notify_one())
                .await;
            assert!(
                watchdog.is_err(),
                "the parked operation must exceed its bound"
            );
            completion
                .try_recv()
                .expect("completion must precede the watchdog error");
        },
        Duration::from_secs(2),
    )
    .expect("the releasing operation must finish");
}

#[test]
fn a_permanently_pending_attempt_is_cancelled_by_the_outer_deadline() {
    let (completed, mut completion) = tokio::sync::oneshot::channel();
    let result = test_runtime::run(
        async move {
            let attempt = Attempt::new(async move {
                let _completion = test_runtime::DropSignal::new(completed);
                std::future::pending::<()>().await;
            });
            attempt.finish(Duration::ZERO, || {}).await
        },
        Duration::from_millis(20),
    );
    assert!(
        result.is_err(),
        "the outer deadline must stop the pending attempt"
    );
    completion
        .try_recv()
        .expect("attempt destruction must precede the deadline error");
}
