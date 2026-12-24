//! Lifecycle-observability tests for server-supervisor cancellation.
//!
//! Metrics use a current-thread runtime because the local recorder must remain
//! installed while accept loops observe cancellation and emit their exits.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

use std::future::{self, Future};

use metrics::with_local_recorder;
use tokio::{
    runtime::Builder,
    sync::oneshot,
    time::{Duration, timeout},
};
use tracing::Instrument;
use tracing_test::traced_test;
use wireframe::{
    metrics::{SERVER_ACCEPT_LOOPS_EXITED, SERVER_SUPERVISOR_CANCELLATIONS},
    server::WireframeServer,
    test_helpers::{JoinOutcome, ServerTaskGuard},
};
use wireframe_testing::{
    ObservabilityHandle,
    TestResult,
    factory,
    unused_listener,
    wait_for_listener_release,
    wait_for_server_readiness,
};

const WORKERS: usize = 2;

/// Upper bound on a graceful drain that was requested explicitly.
///
/// The bound keeps a stalled cleanup from hanging the test; the guard aborts
/// and awaits the task when it expires, so the failure names a timeout rather
/// than leaking a task.
const GRACEFUL_SETTLE: Duration = Duration::from_secs(1);

macro_rules! assert_trace_event {
    ($event:expr, $reason:expr) => {
        logs_assert(|lines: &[&str]| {
            let captured = lines.join("\\n");
            if !lines
                .iter()
                .any(|line| line.contains($event) && line.contains($reason))
            {
                return Err(format!(
                    "trace event {:?} with reason {:?} was not captured; captured logs: {captured}",
                    $event, $reason
                ));
            }
            Ok(())
        });
    };
}

#[traced_test]
#[test]
fn graceful_shutdown_emits_lifecycle_metrics_and_trace() -> TestResult {
    let span = tracing::Span::current();
    let observability = capture_lifecycle_metrics(graceful_shutdown().instrument(span))?;

    assert_lifecycle_metrics(&observability, "graceful")?;
    assert_trace_event!("server_supervisor_cancellation", "graceful");
    assert_trace_event!("server_accept_loop_exited", "graceful");
    Ok(())
}

#[test]
fn spawned_server_stop_emits_graceful_lifecycle_metrics() -> TestResult {
    let observability = capture_lifecycle_metrics(stop_spawned_server())?;

    assert_lifecycle_metrics(&observability, "graceful")
}

#[traced_test]
#[test]
fn dropped_supervisor_emits_lifecycle_metrics_and_trace() -> TestResult {
    let span = tracing::Span::current();
    let observability = capture_lifecycle_metrics(drop_supervisor().instrument(span))?;

    assert_lifecycle_metrics(&observability, "dropped")?;
    assert_trace_event!("server_supervisor_cancellation", "dropped");
    assert_trace_event!("server_accept_loop_exited", "dropped");
    Ok(())
}

#[test]
fn aborted_supervisor_emits_dropped_lifecycle_metrics() -> TestResult {
    let observability = capture_lifecycle_metrics(abort_supervisor())?;

    assert_lifecycle_metrics(&observability, "dropped")
}

fn capture_lifecycle_metrics<F>(future: F) -> TestResult<ObservabilityHandle>
where
    F: Future<Output = TestResult>,
{
    let mut observability = ObservabilityHandle::new();
    run_with_local_metrics(&observability, future)?;
    observability.snapshot();
    Ok(observability)
}

fn run_with_local_metrics<F>(observability: &ObservabilityHandle, future: F) -> TestResult
where
    F: Future<Output = TestResult>,
{
    let runtime = Builder::new_current_thread().enable_all().build()?;
    with_local_recorder(observability.recorder(), || runtime.block_on(future))
}

fn assert_lifecycle_metrics(observability: &ObservabilityHandle, reason: &str) -> TestResult {
    observability
        .assert_counter(SERVER_SUPERVISOR_CANCELLATIONS, [("reason", reason)], 1)
        .map_err(|error| format!("{reason} supervisor cancellation metric missing: {error}"))?;
    observability
        .assert_counter(
            SERVER_ACCEPT_LOOPS_EXITED,
            [("reason", reason)],
            WORKERS as u64,
        )
        .map_err(|error| format!("{reason} accept-loop exit metrics missing: {error}"))?;
    Ok(())
}

async fn graceful_shutdown() -> TestResult {
    let listener = unused_listener()?;
    let server = WireframeServer::new(factory())
        .workers(WORKERS)
        .bind_existing_listener(listener)?;
    let addr = server
        .local_addr()
        .ok_or_else(|| "local address missing".to_owned())?;
    let (ready_tx, ready_rx) = oneshot::channel();
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let span = tracing::Span::current();
    let handle = ServerTaskGuard::new(tokio::spawn(
        async move {
            server
                .ready_signal(ready_tx)
                .run_with_shutdown(async {
                    drop(shutdown_rx.await);
                })
                .await
        }
        .instrument(span),
    ));

    let ((), outcome) = handle
        .run_and_join_within(GRACEFUL_SETTLE, async {
            wait_for_server_readiness(ready_rx).await?;
            shutdown_tx
                .send(())
                .map_err(|()| "server shutdown receiver was dropped")?;
            Ok::<(), wireframe_testing::TestError>(())
        })
        .await?;
    match outcome {
        JoinOutcome::Finished(result) => result?,
        JoinOutcome::Failed(error) => return Err(format!("server task failed: {error}").into()),
        JoinOutcome::TimedOut => return Err("graceful server did not complete in time".into()),
    }
    wait_for_listener_release(addr).await
}

async fn stop_spawned_server() -> TestResult {
    let listener = unused_listener()?;
    let server = WireframeServer::new(factory())
        .workers(WORKERS)
        .bind_existing_listener(listener)?;
    let addr = server
        .local_addr()
        .ok_or_else(|| "local address missing".to_owned())?;
    let (ready_tx, ready_rx) = oneshot::channel();
    let shutdown = server.ready_signal(ready_tx).spawn().await?;

    wait_for_server_readiness(ready_rx).await?;
    shutdown.stop();
    timeout(Duration::from_secs(1), shutdown.drained())
        .await
        .map_err(|_| "spawned server did not drain")??;
    wait_for_listener_release(addr).await
}

async fn drop_supervisor() -> TestResult {
    let listener = unused_listener()?;
    let server = WireframeServer::new(factory())
        .workers(WORKERS)
        .bind_existing_listener(listener)?;
    let addr = server
        .local_addr()
        .ok_or_else(|| "local address missing".to_owned())?;
    let (ready_tx, mut ready_rx) = oneshot::channel();
    let mut supervisor = Box::pin(
        server
            .ready_signal(ready_tx)
            .run_with_shutdown(future::pending()),
    );
    let readiness: TestResult = timeout(Duration::from_secs(1), async {
        tokio::select! {
            ready = &mut ready_rx => ready.map_err(|error| {
                format!("server dropped readiness sender: {error}").into()
            }),
            result = &mut supervisor => Err(format!(
                "server supervisor completed before readiness: {result:?}"
            ).into()),
        }
    })
    .await
    .map_err(|_| "server did not reach readiness")?;
    readiness?;
    drop(supervisor);
    wait_for_listener_release(addr).await
}

async fn abort_supervisor() -> TestResult {
    let listener = unused_listener()?;
    let server = WireframeServer::new(factory())
        .workers(WORKERS)
        .bind_existing_listener(listener)?;
    let addr = server
        .local_addr()
        .ok_or_else(|| "local address missing".to_owned())?;
    let (ready_tx, ready_rx) = oneshot::channel();
    let span = tracing::Span::current();
    let supervisor = ServerTaskGuard::new(tokio::spawn(
        async move {
            server
                .ready_signal(ready_tx)
                .run_with_shutdown(future::pending())
                .await
        }
        .instrument(span),
    ));

    // A cancelled supervisor yields `None`; `Some(())` proves it completed on
    // its own, which this case must reject.
    let ((), stopped) = supervisor
        .run_and_abort(async {
            wait_for_server_readiness(ready_rx).await?;
            Ok::<(), wireframe_testing::TestError>(())
        })
        .await?;
    if stopped.is_some() {
        return Err("aborted server supervisor unexpectedly completed".into());
    }
    wait_for_listener_release(addr).await
}
