//! Observability of a close that preempts a pending connection setup.
//!
//! A connection can now end during setup, before the framed loop starts. That
//! ending must be visible to an operator: it increments the same close
//! preemption counter as the loop, and logs the stage that was preempted plus
//! the connection identifier. Without both signals, a setup-time preemption
//! would be indistinguishable from a loop preemption in a dashboard and
//! absent from the logs.
//!
//! The scenario has a test binary to itself. Log capture is process-wide, so a
//! sibling test logging at the same moment could be mistaken for this
//! connection's record. Metrics are captured on the current thread, so the
//! scenario runs on a current-thread runtime under a local recorder.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

use std::{
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use bytes::Bytes;
use tokio::{io::duplex, sync::Notify, time::timeout};
use wireframe::{
    app::{ConnectionView, Envelope, WireframeApp},
    close::CloseMode,
    metrics::close::CLOSE_PREEMPTIONS,
    serializer::BincodeSerializer,
    session::{ConnectionId, SessionRegistry},
    test_helpers::{JoinOutcome, ServerTaskGuard},
};
use wireframe_testing::{ObservabilityHandle, TestError, TestResult};

/// Longest any step may take before the test fails.
const STEP_BOUND: Duration = Duration::from_secs(10);

/// What the pending setup callback shares with its test.
#[derive(Default)]
struct PendingSetup {
    /// Connection the callback was started for.
    connection_id: Mutex<Option<ConnectionId>>,
    /// Notified once the callback has recorded its connection.
    entered: Notify,
}

/// Publish one connection, close it while setup is pending, and return its id.
async fn close_during_setup(
    registry: Arc<SessionRegistry<Bytes>>,
    pending: Arc<PendingSetup>,
) -> TestResult<ConnectionId> {
    let setup_pending = Arc::clone(&pending);
    let prepared = WireframeApp::<BincodeSerializer, (), Envelope>::new()?
        .with_session_registry(Arc::clone(&registry))
        .on_connection_setup(move |connection: ConnectionView<'static>| {
            let shared = Arc::clone(&setup_pending);
            async move {
                *shared
                    .connection_id
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = connection.connection_id();
                shared.entered.notify_one();
                std::future::pending::<()>().await;
            }
        })?
        .prepare()
        .await
        .map_err(|error| format!("prepare app: {error}"))?;
    let (client, server) = duplex(64);
    let connection = ServerTaskGuard::new(tokio::spawn(async move {
        prepared.handle_connection_result(server).await
    }));

    let (connection_id, outcome) = connection
        .run_and_join_within(STEP_BOUND, async {
            timeout(STEP_BOUND, pending.entered.notified())
                .await
                .map_err(|_| TestError::Msg("connection setup never started".into()))?;
            let connection_id = pending
                .connection_id
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .ok_or_else(|| TestError::Msg("setup observed no connection identifier".into()))?;
            let handle = registry.get(&connection_id).ok_or_else(|| {
                TestError::Msg("the connection should be published while setup runs".into())
            })?;
            handle
                .request_close(CloseMode::Immediate)
                .map_err(|error| {
                    TestError::Msg(format!("the close request was refused: {error}"))
                })?;
            Ok::<ConnectionId, TestError>(connection_id)
        })
        .await?;
    match outcome {
        JoinOutcome::Finished(Ok(())) => {}
        JoinOutcome::Finished(Err(error)) => {
            return Err(format!("the connection task failed: {error}").into());
        }
        JoinOutcome::Failed(error) => {
            return Err(format!("the connection task panicked: {error}").into());
        }
        JoinOutcome::TimedOut => {
            return Err("the connection outlived its close".into());
        }
    }
    drop(client);
    Ok(connection_id)
}

/// Whether `record` names `value` for the structured field `key`.
fn names_field(record: &str, key: &str, value: &str) -> bool {
    record.contains(&format!("{key}={value}")) || record.contains(&format!("{key}=\"{value}\""))
}

/// Whether one log record reports this connection's setup preemption.
fn is_setup_preemption(record: &str, identity: &str) -> bool {
    if !record.contains("connection setup preempted before it produced state") {
        return false;
    }
    if !record.contains(identity) {
        return false;
    }
    if !names_field(record, "stage", "setup") {
        return false;
    }
    names_field(record, "cause", "close_request")
}

/// The setup preemption names its stage, cause, and connection in one record.
fn assert_setup_log(
    logs: &mut wireframe_testing::LoggerHandle,
    connection_id: ConnectionId,
) -> TestResult {
    let identity = format!("{connection_id:?}");
    let reported = std::iter::from_fn(|| logs.pop())
        .any(|record| is_setup_preemption(record.args(), &identity));
    if reported {
        Ok(())
    } else {
        Err(format!("no setup-preemption log named {identity} with its stage and cause").into())
    }
}

/// A close that preempts setup is counted and logged with the setup stage.
#[test]
fn a_setup_preempted_by_a_close_is_logged_and_counted_at_the_setup_stage() -> TestResult {
    let mut observability = ObservabilityHandle::new();
    observability.clear();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let registry = Arc::new(SessionRegistry::new());
    let pending = Arc::new(PendingSetup::default());
    let connection_id = metrics::with_local_recorder(observability.recorder(), || {
        runtime.block_on(close_during_setup(registry, pending))
    })?;
    observability.snapshot();

    let counted = observability.counter(CLOSE_PREEMPTIONS, [("cause", "close_request")]);
    if counted != 1 {
        return Err(format!(
            "the setup preemption should count once under close_request, got {counted}"
        )
        .into());
    }
    let drained = observability.counter(CLOSE_PREEMPTIONS, [("cause", "server_drain")]);
    if drained != 0 {
        return Err(format!(
            "no server drain was requested, so none may be counted, got {drained}"
        )
        .into());
    }
    assert_setup_log(observability.logs(), connection_id)
}
