//! Close counters driven through the real connection loop.
//!
//! The recorder is thread-local and the test runtime is current-thread, so
//! these counts describe only the two connections this scenario drives: one
//! closed gracefully while idle, and one closed immediately while its handler
//! is stalled.

use std::{sync::Arc, time::Duration};

use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};
use tokio::{net::TcpStream, sync::Notify, time::timeout};
use wireframe::{
    close::{CloseMode, CloseOutcome},
    metrics::close::{CLOSE_OUTCOMES, CLOSE_PREEMPTIONS, CLOSE_REQUESTS},
    push::PushHandle,
};
use wireframe_testing::TestResult;

use super::{
    STALLED_ROUTE,
    stalled_handler,
    support::{CloseFixture, EVENT_TIMEOUT, only_connection, send_request, spawn_server},
};

/// One visible close of each kind records its mode, outcome, and cause.
#[tokio::test]
async fn requested_closes_are_counted_by_mode_outcome_and_cause() -> TestResult {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _recorder = ::metrics::set_default_local_recorder(&recorder);

    let entered = Arc::new(Notify::new());
    let (fixture, default_app) = CloseFixture::new()?;
    let app = default_app.route_response(STALLED_ROUTE, stalled_handler(Arc::clone(&entered)))?;
    let (addr, _shutdown) = spawn_server(app).await?;

    graceful_idle_connection(addr, &fixture).await?;
    immediate_stalled_connection(addr, &fixture, &entered).await?;

    assert_counts(&snapshotter)
}

/// A repeated server drain is counted once.
///
/// `DrainSignal::request` keeps only the first deadline, so a second
/// `stop_with_drain` changes no drain state and must not move the counter.
#[tokio::test]
async fn a_repeated_drain_request_is_counted_once() -> TestResult {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _recorder = ::metrics::set_default_local_recorder(&recorder);

    let (_fixture, app) = CloseFixture::new()?;
    let (_addr, shutdown) = spawn_server(app).await?;
    shutdown.stop_with_drain(Duration::from_secs(5));
    // The repeat stores no new deadline, so it is the same close.
    shutdown.stop_with_drain(Duration::from_secs(5));
    timeout(EVENT_TIMEOUT, shutdown.drained())
        .await
        .map_err(|_| "the drain should finish once requested")??;

    let rows: Vec<_> = snapshotter
        .snapshot()
        .into_vec()
        .into_iter()
        .map(|(key, _, _, value)| (key, value))
        .collect();
    let observed = count(&rows, CLOSE_REQUESTS, "mode", "drain");
    if observed != Some(1) {
        return Err(
            format!("a repeated drain request should be counted once, got {observed:?}").into(),
        );
    }
    Ok(())
}

/// Close one idle connection gracefully and require a flush.
async fn graceful_idle_connection(
    addr: std::net::SocketAddr,
    fixture: &CloseFixture,
) -> TestResult {
    let client = TcpStream::connect(addr).await?;
    let (_, handle) = only_connection(&fixture.protocol).await?;
    let outcome = close_with(&handle, CloseMode::graceful(Duration::from_secs(5))).await?;
    drop(client);
    if outcome != CloseOutcome::Flushed {
        return Err(format!("an idle graceful close should flush, got {outcome:?}").into());
    }
    Ok(())
}

/// Close a stalled handler's connection immediately and require abandonment.
async fn immediate_stalled_connection(
    addr: std::net::SocketAddr,
    fixture: &CloseFixture,
    entered: &Notify,
) -> TestResult {
    let mut client = TcpStream::connect(addr).await?;
    let records = fixture.protocol.wait_for_setups(2).await?;
    let handle = records
        .get(1)
        .ok_or("the second connection should have completed setup")?
        .handle
        .clone();
    send_request(&mut client, STALLED_ROUTE, b"").await?;
    timeout(EVENT_TIMEOUT, entered.notified())
        .await
        .map_err(|_| "the stalled handler never started")?;
    let outcome = close_with(&handle, CloseMode::Immediate).await?;
    drop(client);
    if outcome != CloseOutcome::Abandoned {
        return Err(
            format!("an immediate close abandons a stalled handler, got {outcome:?}").into(),
        );
    }
    Ok(())
}

/// Record one close through the handle and return its outcome.
async fn close_with(
    handle: &PushHandle<bytes::Bytes>,
    mode: CloseMode,
) -> TestResult<CloseOutcome> {
    handle
        .close(mode)
        .await
        .map_err(|error| format!("the close should be recorded: {error}").into())
}

/// Require each expected counter to have moved exactly once.
fn assert_counts(snapshotter: &Snapshotter) -> TestResult {
    let rows: Vec<_> = snapshotter
        .snapshot()
        .into_vec()
        .into_iter()
        .map(|(key, _, _, value)| (key, value))
        .collect();
    let expected = [
        (CLOSE_REQUESTS, "mode", "graceful"),
        (CLOSE_REQUESTS, "mode", "immediate"),
        (CLOSE_OUTCOMES, "outcome", "flushed"),
        (CLOSE_OUTCOMES, "outcome", "abandoned"),
        (CLOSE_PREEMPTIONS, "cause", "close_request"),
    ];
    for (metric, label_key, label_value) in expected {
        let observed = count(&rows, metric, label_key, label_value);
        if observed != Some(1) {
            return Err(format!(
                "{metric}{{{label_key}={label_value}}} should be counted once, got {observed:?}"
            )
            .into());
        }
    }
    if count(&rows, CLOSE_PREEMPTIONS, "cause", "server_drain").is_some() {
        return Err("no server drain was requested, so none may be counted".into());
    }
    Ok(())
}

/// Whether `key` carries the requested label pair.
fn has_label(key: &metrics_util::CompositeKey, label_key: &str, label_value: &str) -> bool {
    key.key()
        .labels()
        .any(|label| label.key() == label_key && label.value() == label_value)
}

/// The recorded total over every matching series, or `None` if none exists.
fn count(
    rows: &[(metrics_util::CompositeKey, DebugValue)],
    metric: &str,
    label_key: &str,
    label_value: &str,
) -> Option<u64> {
    rows.iter()
        .filter(|(key, _)| key.key().name() == metric && has_label(key, label_key, label_value))
        .filter_map(|(_, value)| match value {
            DebugValue::Counter(total) => Some(*total),
            _ => None,
        })
        .reduce(u64::saturating_add)
}
