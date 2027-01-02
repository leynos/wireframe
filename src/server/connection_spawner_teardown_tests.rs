//! Teardown coverage for raw-phase hand-over.
//!
//! The tests drive `run_raw_phase` in `connection_spawner_raw_phase.rs`
//! through the connection spawner. They check that the separate teardown is
//! awaited exactly once after completion, cancellation, and a caught panic,
//! and that the active-connection gauge and drain observation follow it.
//!
//! The raw runner and its separate teardown are awaited inside the tracked
//! task. These tests pin completion, cancellation, and panic paths, including
//! accounting and drain while the teardown is still pending.

use std::{
    sync::{
        Arc,
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};
use tokio::{
    net::TcpStream,
    sync::{Notify, oneshot},
    time::timeout,
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use super::{
    ActiveConnection,
    ConnectionTask,
    PreambleHooks,
    TestPreamble,
    connected_pair,
    prepared_default_app,
    read_active_gauge,
    spawn_connection_task,
    with_current_thread_recorder,
    write_preamble,
};
use crate::{
    close::ConnectionStop,
    server::{PreambleOutcome, PreambleSuccessSlot, RawPhaseTeardown},
};

/// Build preamble hooks with a raw runner and a separate teardown.
fn handover_hooks_with_teardown<H, T>(
    initial_runner: H,
    initial_teardown: T,
) -> PreambleHooks<TestPreamble>
where
    H: FnOnce(TcpStream, Vec<u8>) -> futures::future::BoxFuture<'static, ()> + Send + 'static,
    T: FnOnce() -> futures::future::BoxFuture<'static, ()> + Send + 'static,
{
    let handoff_slot = Arc::new(Mutex::new(Some((initial_runner, initial_teardown))));
    PreambleHooks {
        on_success: Some(PreambleSuccessSlot::Outcome(Arc::new(
            move |_preamble: &TestPreamble, _stream| {
                let slot = Arc::clone(&handoff_slot);
                Box::pin(async move {
                    let (runner, teardown) = slot
                        .lock()
                        .map_err(|_| std::io::Error::other("handoff slot poisoned"))?
                        .take()
                        .ok_or_else(|| std::io::Error::other("handoff ran twice"))?;
                    Ok(PreambleOutcome::handover_with_teardown(runner, teardown))
                })
            },
        ))),
        on_failure: None,
        strategy: None,
        timeout: None,
    }
}

/// Write the hand-over preamble through the test peer.
async fn start_handover(client: &mut TcpStream) {
    let written = write_preamble(
        client,
        &TestPreamble {
            id: 11,
            message: String::from("handover"),
        },
    )
    .await;
    assert!(written.is_ok(), "writing the preamble must succeed");
}

/// Wait for a teardown start signal, failing the test on timeout.
async fn wait_for_teardown_start(receiver: oneshot::Receiver<()>, context: &str) {
    let timed = timeout(Duration::from_secs(5), receiver).await;
    assert!(timed.is_ok(), "{context}");
    let arrived = timed.ok().and_then(Result::ok);
    assert!(arrived.is_some(), "teardown start signal");
}

/// Assert that a pending teardown keeps the connection counted and the drain
/// waiting.
async fn assert_drain_waits(tracker: &TaskTracker, snapshotter: &Snapshotter) {
    assert_eq!(
        read_active_gauge(snapshotter),
        1.0,
        "a pending teardown must keep the connection counted"
    );
    tracker.close();
    assert!(
        timeout(Duration::from_millis(50), tracker.wait())
            .await
            .is_err(),
        "the tracker must wait for the teardown to finish"
    );
}

/// Wait for the tracked task to finish, failing the test on timeout.
async fn wait_for_drain(tracker: &TaskTracker, context: &str) {
    let drained = timeout(Duration::from_secs(5), tracker.wait()).await;
    assert!(drained.is_ok(), "{context}");
}

/// Fire a oneshot sender held in a mutex, if it is still present.
fn send_signal(slot: &Mutex<Option<oneshot::Sender<()>>>) {
    if let Ok(mut guard) = slot.lock()
        && let Some(tx) = guard.take()
    {
        let _sent = tx.send(());
    }
}

/// Await a oneshot receiver held in a mutex, releasing the lock first.
async fn await_signal(slot: &Mutex<Option<oneshot::Receiver<()>>>) {
    let receiver = slot.lock().ok().and_then(|mut guard| guard.take());
    if let Some(rx) = receiver {
        let _released = rx.await;
    }
}

/// Record one teardown run when a counter is supplied.
fn bump(counter: Option<&Arc<AtomicUsize>>) {
    if let Some(runs) = counter {
        runs.fetch_add(1, Ordering::SeqCst);
    }
}

/// Teardown that records a run, signals its start, and waits for release.
fn gated_teardown(
    started: Arc<Mutex<Option<oneshot::Sender<()>>>>,
    release: Arc<Mutex<Option<oneshot::Receiver<()>>>>,
    counter: Option<Arc<AtomicUsize>>,
) -> RawPhaseTeardown {
    Box::new(move || {
        Box::pin(async move {
            bump(counter.as_ref());
            send_signal(&started);
            await_signal(&release).await;
        })
    })
}

/// A completion teardown is awaited; the connection stays counted meanwhile.
#[test]
fn teardown_is_awaited_after_completion() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    with_current_thread_recorder(&recorder, async move {
        let (mut client, stream) = connected_pair().await.expect("connect test pair");
        let app = prepared_default_app().await.expect("prepare default app");
        let tracker = TaskTracker::new();
        let (started_tx, started_rx) = oneshot::channel::<()>();
        let (release_tx, release_rx) = oneshot::channel::<()>();
        let started_slot = Arc::new(Mutex::new(Some(started_tx)));
        let release_slot = Arc::new(Mutex::new(Some(release_rx)));
        let hooks = handover_hooks_with_teardown(
            |_stream, _unread| Box::pin(async {}),
            gated_teardown(started_slot, release_slot, None),
        );
        spawn_connection_task(
            ConnectionTask {
                stream,
                service: app,
                hooks,
                connection: ActiveConnection::new(),
                stop: ConnectionStop::stopped_by(CancellationToken::new()),
            },
            &tracker,
        );

        start_handover(&mut client).await;
        wait_for_teardown_start(started_rx, "teardown must start after the runner completes").await;

        assert_drain_waits(&tracker, &snapshotter).await;

        let _released = release_tx.send(());
        wait_for_drain(&tracker, "teardown completion must let the tracker drain").await;
        assert_eq!(
            read_active_gauge(&snapshotter),
            -1.0,
            "teardown completion must release the gauge"
        );
    })
    .expect("run the completion teardown scenario");
}

/// A cancelled raw phase still awaits its teardown exactly once.
#[test]
fn teardown_is_awaited_after_cancellation() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    with_current_thread_recorder(&recorder, async move {
        let (mut client, stream) = connected_pair().await.expect("connect test pair");
        let app = prepared_default_app().await.expect("prepare default app");
        let tracker = TaskTracker::new();
        let shutdown = CancellationToken::new();
        let runner_started = Arc::new(Notify::new());
        let teardowns = Arc::new(AtomicUsize::new(0));
        let (started_tx, started_rx) = oneshot::channel::<()>();
        let (release_tx, release_rx) = oneshot::channel::<()>();
        let started_slot = Arc::new(Mutex::new(Some(started_tx)));
        let release_slot = Arc::new(Mutex::new(Some(release_rx)));
        let runner_notify = Arc::clone(&runner_started);
        let teardown_counter = Arc::clone(&teardowns);
        let hooks = handover_hooks_with_teardown(
            move |_stream, _unread| {
                let notify = Arc::clone(&runner_notify);
                Box::pin(async move {
                    notify.notify_one();
                    std::future::pending::<()>().await;
                })
            },
            gated_teardown(started_slot, release_slot, Some(teardown_counter)),
        );
        spawn_connection_task(
            ConnectionTask {
                stream,
                service: app,
                hooks,
                connection: ActiveConnection::new(),
                stop: ConnectionStop::stopped_by(shutdown.clone()),
            },
            &tracker,
        );

        start_handover(&mut client).await;
        timeout(Duration::from_secs(5), runner_started.notified())
            .await
            .expect("the runner must start");
        shutdown.cancel();
        wait_for_teardown_start(started_rx, "teardown must run after cancellation").await;

        assert_drain_waits(&tracker, &snapshotter).await;

        let _released = release_tx.send(());
        wait_for_drain(&tracker, "the cancellation teardown must drain").await;
        assert_eq!(
            teardowns.load(Ordering::SeqCst),
            1,
            "cancellation must run the teardown exactly once"
        );
        assert_eq!(
            read_active_gauge(&snapshotter),
            -1.0,
            "cancellation teardown must release the gauge"
        );
    })
    .expect("run the cancellation teardown scenario");
}

/// A runner panic runs teardown first and is then counted once.
#[test]
fn teardown_runs_before_a_runner_panic_is_counted() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    with_current_thread_recorder(&recorder, async move {
        let (mut client, stream) = connected_pair().await.expect("connect test pair");
        let app = prepared_default_app().await.expect("prepare default app");
        let tracker = TaskTracker::new();
        let teardowns = Arc::new(AtomicUsize::new(0));
        let teardown_counter = Arc::clone(&teardowns);
        let hooks = handover_hooks_with_teardown(
            |_stream, _unread| Box::pin(async { panic!("raw phase panic") }),
            move || {
                let counter = Arc::clone(&teardown_counter);
                Box::pin(async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                })
            },
        );
        spawn_connection_task(
            ConnectionTask {
                stream,
                service: app,
                hooks,
                connection: ActiveConnection::new(),
                stop: ConnectionStop::stopped_by(CancellationToken::new()),
            },
            &tracker,
        );

        start_handover(&mut client).await;
        tracker.close();
        wait_for_drain(&tracker, "the panicking raw phase must drain").await;
        assert_eq!(
            teardowns.load(Ordering::SeqCst),
            1,
            "the panic path must run the teardown exactly once"
        );
        // Read the gauge and the panic counter from one snapshot: a snapshot
        // drains the recorder's accumulated readings, so a second snapshot
        // would not see the panic that already happened.
        let samples = snapshotter.snapshot().into_vec();
        let gauge = samples
            .iter()
            .find_map(|(key, _, _, value)| {
                if key.key().name() != crate::metrics::CONNECTIONS_ACTIVE {
                    return None;
                }
                match value {
                    DebugValue::Gauge(reading) => Some(**reading),
                    _ => None,
                }
            })
            .unwrap_or(0.0);
        assert_eq!(
            gauge, 0.0,
            "the panic path must net the gauge change to zero"
        );
        assert!(
            samples.iter().any(|(key, _, _, value)| {
                key.key().name() == crate::metrics::CONNECTION_PANICS
                    && matches!(value, DebugValue::Counter(count) if *count == 1)
            }),
            "the re-raised runner panic must be counted once"
        );
    })
    .expect("run the panicking teardown scenario");
}
