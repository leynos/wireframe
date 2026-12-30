//! Owned runtimes bound cooperative test operations and reap their spawned tasks.
//!
//! The outer timer is independent of each operation's inner watchdog. On expiry
//! the operation is dropped and the owned runtime cancels its tasks before the
//! timeout is reported. Non-yielding code and blocking destructors require
//! process isolation, since an async runtime cannot pre-empt them.

use std::{
    future::Future,
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    time::Duration,
};

use tokio::runtime::{Builder, Runtime};

use super::TestResult;

/// Cancellation tolerance asserted for the cooperative watchdog regression.
const CANCELLATION_TOLERANCE: Duration = Duration::from_secs(2);

/// Run a cooperative test on a current-thread runtime with an outer deadline.
pub(crate) fn run<F: Future>(case: F, bound: Duration) -> TestResult<F::Output> {
    run_with_builder(Builder::new_current_thread(), case, bound)
}

/// Run a test needing concurrent worker progress during a synchronous callback.
pub(crate) fn run_multi<F: Future>(case: F, bound: Duration) -> TestResult<F::Output> {
    let mut builder = Builder::new_multi_thread();
    builder.worker_threads(2);
    run_with_builder(builder, case, bound)
}

/// Build and retain the runtime until all operation and task cleanup is observed.
fn run_with_builder<F: Future>(
    mut builder: Builder,
    case: F,
    bound: Duration,
) -> TestResult<F::Output> {
    let runtime = builder.enable_all().build()?;
    let (retained, result) = run_on(runtime, case, bound);
    if let Some(completed_runtime) = retained {
        reap(completed_runtime)?;
    }
    result
}

/// Retain a caller's runtime on success, consuming it if its operation expires.
pub(crate) fn run_on<F: Future>(
    runtime: Runtime,
    case: F,
    bound: Duration,
) -> (Option<Runtime>, TestResult<F::Output>) {
    let result = catch_unwind(AssertUnwindSafe(|| {
        runtime.block_on(async { tokio::time::timeout(bound, case).await })
    }));
    match result {
        Ok(Ok(outcome)) => (Some(runtime), Ok(outcome)),
        Ok(Err(_)) => {
            let cleanup = reap(runtime);
            (
                None,
                cleanup.and(Err(
                    "the owned test runtime exceeded its outer deadline".into()
                )),
            )
        }
        Err(payload) => {
            let _cleanup = reap(runtime);
            resume_unwind(payload)
        }
    }
}

/// Cancel runtime tasks and require observed completion before returning.
pub(crate) fn reap(runtime: Runtime) -> TestResult {
    let metrics = runtime.metrics();
    drop(runtime);
    if metrics.num_alive_tasks() != 0 {
        return Err("test runtime tasks remained alive after runtime teardown".into());
    }
    Ok(())
}

/// Notify the observer when a cancelled future's owned state is destroyed.
pub(crate) struct DropSignal(Option<tokio::sync::oneshot::Sender<()>>);

impl DropSignal {
    /// Retain the completion sender until cancellation destroys this value.
    pub(crate) fn new(completed: tokio::sync::oneshot::Sender<()>) -> Self { Self(Some(completed)) }
}

impl Drop for DropSignal {
    fn drop(&mut self) {
        if let Some(completed) = self.0.take() {
            let _sent = completed.send(());
        }
    }
}

/// Capture the guard before scheduling so cancellation always signals.
fn spawn_pending_worker(
    signal: tokio::sync::oneshot::Sender<()>,
    ready: tokio::sync::oneshot::Sender<()>,
) -> tokio::task::JoinHandle<()> {
    let completion = DropSignal::new(signal);
    tokio::spawn(async move {
        let _completion = completion;
        let _sent = ready.send(());
        std::future::pending::<()>().await;
    })
}

/// The single runtime thread cannot poll the worker before the abort.
#[tokio::test(flavor = "current_thread")]
async fn aborting_an_unpolled_worker_reports_cancellation() {
    let (signal, mut completed) = tokio::sync::oneshot::channel();
    let (ready, mut readiness) = tokio::sync::oneshot::channel();
    let worker = spawn_pending_worker(signal, ready);
    worker.abort();
    assert!(
        worker.await.is_err_and(|error| error.is_cancelled()),
        "the worker must join as cancelled"
    );
    assert!(
        matches!(
            readiness.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Closed)
        ),
        "the worker must never have reached its first poll"
    );
    assert!(
        completed.try_recv().is_ok(),
        "cancellation before the first poll must release the worker's state"
    );
}

#[rstest::rstest]
#[case::current_thread(false)]
#[case::multiple_workers(true)]
fn a_permanently_pending_operation_is_stopped_and_its_worker_is_reaped(
    #[case] multiple_workers: bool,
) {
    let (signal, mut completed) = tokio::sync::oneshot::channel();
    let started = std::time::Instant::now();
    let case = async move {
        let (ready, readiness) = tokio::sync::oneshot::channel();
        let worker = spawn_pending_worker(signal, ready);
        readiness.await.expect("worker must start");
        let _owned_worker = worker;
        std::future::pending::<()>().await;
    };
    let result = if multiple_workers {
        run_multi(case, Duration::from_millis(20))
    } else {
        run(case, Duration::from_millis(20))
    };
    assert!(
        result.is_err(),
        "the pending case must hit its outer deadline"
    );
    assert!(
        completed.try_recv().is_ok(),
        "runtime cancellation must reap its worker"
    );
    assert!(
        started.elapsed() < CANCELLATION_TOLERANCE + Duration::from_secs(1),
        "failure must remain bounded"
    );
}
