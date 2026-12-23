//! Startup cancellation coverage for the server runtime.

#[cfg(feature = "metrics")]
use std::io;
#[cfg(feature = "metrics")]
use std::time::Instant;

#[cfg(feature = "metrics")]
use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};
use tokio::{
    sync::oneshot,
    time::{Duration, timeout},
};

#[cfg(feature = "metrics")]
use super::startup::{prepare_application_or_shutdown, prepare_or_shutdown};
use super::{WireframeServer, test_support::preparation_factory};
#[cfg(feature = "metrics")]
use crate::app::{PrepareError, WireframeApp};
#[cfg(feature = "metrics")]
use crate::{
    metrics::{SERVER_STARTUP_DURATION, SERVER_STARTUP_FAILURES},
    server::ServerError,
};
use crate::{
    server::test_util::free_listener,
    test_helpers::{JoinOutcome, ServerTaskGuard},
    testkit::TestError,
};

/// Shutdown cancels a blocked preparation without publishing readiness.
#[tokio::test]
async fn shutdown_interrupts_blocked_preparation_before_readiness()
-> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let (entered, _barrier, factory) = preparation_factory();
    let server = WireframeServer::new(factory).bind_existing_listener(free_listener()?)?;
    let (ready_tx, ready_rx) = oneshot::channel();
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let supervisor = ServerTaskGuard::new(tokio::spawn(async move {
        server
            .ready_signal(ready_tx)
            .run_with_shutdown(async {
                drop(shutdown_rx.await);
            })
            .await
    }));

    let ((), outcome) = supervisor
        .run_and_join_within(Duration::from_secs(1), async move {
            timeout(Duration::from_secs(1), entered.notified())
                .await
                .map_err(|_| "application preparation did not start")?;
            shutdown_tx
                .send(())
                .map_err(|()| "server shutdown receiver was dropped")?;
            Ok::<(), TestError>(())
        })
        .await?;
    match outcome {
        JoinOutcome::Finished(result) => result.map_err(TestError::from)?,
        JoinOutcome::Failed(error) => {
            return Err(format!("server task failed: {error}").into());
        }
        JoinOutcome::TimedOut => return Err("blocked preparation ignored shutdown".into()),
    }
    if ready_rx.await.is_ok() {
        return Err("server signalled readiness after interrupted preparation".into());
    }
    Ok(())
}

/// Factory startup failures emit one bounded observability counter.
#[cfg(feature = "metrics")]
#[test]
fn factory_failure_records_a_bounded_startup_metric() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let result = metrics::with_local_recorder(&recorder, || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime should build");
        runtime.block_on(async {
            let factory = || -> Result<WireframeApp, io::Error> {
                Err(io::Error::other("application construction failed"))
            };
            let server = WireframeServer::new(factory)
                .bind_existing_listener(free_listener().expect("test listener should bind"))
                .expect("test server should bind");
            server.run_with_shutdown(std::future::pending()).await
        })
    });

    assert!(
        matches!(result, Err(ServerError::FactoryBuild(_))),
        "assertion failed: matches!(result, Err(ServerError::FactoryBuild(_)))"
    );
    assert_factory_failure_startup_metrics(&snapshotter);
}

/// Assert the bounded startup metrics emitted for a factory construction failure.
#[cfg(feature = "metrics")]
fn assert_factory_failure_startup_metrics(snapshotter: &Snapshotter) {
    let metrics = snapshotter.snapshot().into_vec();
    assert!(
        metrics.iter().any(|(key, _, _, value)| {
            key.key().name() == SERVER_STARTUP_FAILURES
                && key
                    .key()
                    .labels()
                    .any(|label| label.key() == "stage" && label.value() == "factory_build")
                && matches!(value, DebugValue::Counter(count) if *count == 1)
        }),
        "assertion failed: metrics.iter().any(|(key, _, _, value)| {{ key.key().name() == \
         SERVER_STARTUP_FAILURES && key .key() .labels() .any(|label| label.key() == \"stage\" && \
         label.value() == \"factory_build\") && matches!(value, DebugValue::Counter(count) if \
         *count == 1) }})"
    );
    assert!(
        metrics.iter().any(|(key, _, _, value)| {
            key.key().name() == SERVER_STARTUP_DURATION
                && key
                    .key()
                    .labels()
                    .any(|label| label.key() == "outcome" && label.value() == "factory_build")
                && matches!(value, DebugValue::Histogram(_))
        }),
        "assertion failed: metrics.iter().any(|(key, _, _, value)| {{ key.key().name() == \
         SERVER_STARTUP_DURATION && key .key() .labels() .any(|label| label.key() == \"outcome\" \
         && label.value() == \"factory_build\") && matches!(value, DebugValue::Histogram(_)) }})"
    );
}

#[cfg(feature = "metrics")]
fn assert_startup_duration_outcome(snapshotter: &Snapshotter, expected_outcome: &str) {
    let metrics = snapshotter.snapshot().into_vec();
    assert!(
        metrics.iter().any(|(key, _, _, value)| {
            key.key().name() == SERVER_STARTUP_DURATION
                && key.key().labels().count() == 1
                && key
                    .key()
                    .labels()
                    .any(|label| label.key() == "outcome" && label.value() == expected_outcome)
                && matches!(value, DebugValue::Histogram(_))
        }),
        "assertion failed: metrics.iter().any(|(key, _, _, value)| {{ key.key().name() == \
         SERVER_STARTUP_DURATION && key.key().labels().count() == 1 && key .key() .labels() \
         .any(|label| label.key() == \"outcome\" && label.value() == expected_outcome) && \
         matches!(value, DebugValue::Histogram(_)) }})"
    );
}

/// Interrupted preparation records a bounded cancelled startup duration.
#[cfg(feature = "metrics")]
#[test]
fn cancelled_preparation_records_a_bounded_startup_metric() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let result = metrics::with_local_recorder(&recorder, || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime should build");
        runtime.block_on(async {
            let (entered, _barrier, factory) = preparation_factory();
            let (shutdown_tx, shutdown_rx) = oneshot::channel();
            tokio::spawn(async move {
                entered.notified().await;
                let _shutdown_sent = shutdown_tx.send(());
            });
            prepare_application_or_shutdown(
                factory,
                async {
                    drop(shutdown_rx.await);
                },
                Instant::now(),
            )
            .await
        })
    });

    assert!(
        matches!(result, Ok(None)),
        "assertion failed: matches!(result, Ok(None))"
    );
    assert_startup_duration_outcome(&snapshotter, "cancelled");
}

/// Preparation failures record their bounded startup-duration outcome.
#[cfg(feature = "metrics")]
#[test]
fn preparation_failure_records_a_bounded_startup_metric() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let result = metrics::with_local_recorder(&recorder, || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime should build");
        runtime.block_on(prepare_or_shutdown(
            async {
                Err::<(), _>(PrepareError::MiddlewareTransform {
                    source: Box::new(io::Error::other("preparation failed")),
                })
            },
            std::future::pending(),
            Instant::now(),
        ))
    });

    assert!(
        matches!(result, Err(ServerError::Prepare(_))),
        "assertion failed: matches!(result, Err(ServerError::Prepare(_)))"
    );
    assert_startup_duration_outcome(&snapshotter, "preparation");
}

/// Successful startup records its bounded duration after workers are installed.
#[cfg(feature = "metrics")]
#[test]
fn successful_startup_records_a_bounded_startup_metric() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let result = metrics::with_local_recorder(&recorder, || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime should build");
        runtime.block_on(start_default_server_and_stop_when_ready())
    });

    assert!(result.is_ok(), "server startup failed: {result:?}");
    assert_startup_duration_outcome(&snapshotter, "success");
}

#[cfg(feature = "metrics")]
async fn start_default_server_and_stop_when_ready()
-> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let server = WireframeServer::new(|| -> WireframeApp { WireframeApp::default() })
        .bind_existing_listener(free_listener()?)?;
    let (ready_tx, ready_rx) = oneshot::channel();
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let supervisor = ServerTaskGuard::new(tokio::spawn(async move {
        server
            .ready_signal(ready_tx)
            .run_with_shutdown(wait_for_shutdown_signal(shutdown_rx))
            .await
    }));

    let ((), server_result) = supervisor
        .run_and_join(async move {
            ready_rx.await?;
            shutdown_tx.send(()).map_err(|()| {
                TestError::Msg("server stopped before shutdown was signalled".into())
            })?;
            Ok::<(), TestError>(())
        })
        .await?;
    server_result.map_err(TestError::from)?;
    Ok(())
}

#[cfg(feature = "metrics")]
async fn wait_for_shutdown_signal(shutdown_rx: oneshot::Receiver<()>) { drop(shutdown_rx.await); }
