//! Gauge regressions for accepted-connection accounting.
//!
//! The accept loop registers a connection before spawning its task, so the
//! active-connection gauge must cover the preamble handshake, application
//! processing, teardown, and panic recovery. Each test drives one connection
//! on a current-thread runtime so the thread-local recorder sees every update.
//! A snapshot drains the recorder's gauge, so each reading is the change since
//! the previous snapshot rather than an absolute value.

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::Notify,
    time::timeout,
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use super::{ConnectionTask, PreambleHooks, spawn_connection_task};
use crate::{
    app::{Envelope, WireframeApp},
    connection::ActiveConnection,
    preamble::write_preamble,
    server::{PreambleOutcome, PreambleSuccessSlot, test_util::TestPreamble},
};

/// A single-byte preamble prefix that the decoder cannot complete.
const PARTIAL_PREAMBLE: [u8; 1] = [0x00];

/// A preamble whose declared string length exceeds the decode budget.
///
/// The layout is a four-byte identifier followed by an eight-byte big-endian
/// length of `u64::MAX`, which bincode rejects before allocating.
const OVERSIZED_PREAMBLE: [u8; 12] = [
    0x00, 0x00, 0x00, 0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
];

/// Bind a loopback listener and return the connected client and server ends.
async fn connected_pair() -> std::io::Result<(TcpStream, TcpStream)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let client = TcpStream::connect(addr).await?;
    let (stream, _) = listener.accept().await?;
    Ok((client, stream))
}

/// Prepare a default application shared by the gauge tests.
async fn prepared_default_app() -> std::io::Result<Arc<crate::app::PreparedApp>> {
    WireframeApp::<crate::serializer::BincodeSerializer, (), Envelope>::default()
        .prepare()
        .await
        .map(Arc::new)
        .map_err(std::io::Error::other)
}

/// Snapshot the active-connection gauge, draining the change it accumulated.
///
/// [`Snapshotter::snapshot`] swaps each gauge back to zero, so the reading is
/// the change since the previous snapshot; after an increment and its matching
/// decrement it reports `0.0`.
fn read_active_gauge(snapshotter: &Snapshotter) -> f64 {
    snapshotter
        .snapshot()
        .into_vec()
        .into_iter()
        .find_map(|(key, _, _, value)| {
            if key.key().name() != crate::metrics::CONNECTIONS_ACTIVE {
                return None;
            }
            match value {
                DebugValue::Gauge(reading) => Some(*reading),
                _ => None,
            }
        })
        .unwrap_or(0.0)
}

/// Drive `body` inside a local recorder on a current-thread runtime.
fn with_current_thread_recorder(
    recorder: &DebuggingRecorder,
    body: impl std::future::Future<Output = ()>,
) -> std::io::Result<()> {
    ::metrics::with_local_recorder(recorder, || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        runtime.block_on(body);
        Ok(())
    })
}

/// Preamble hooks that accept any handshake without extra callbacks.
///
/// The struct literal avoids `PreambleHooks::default()`, whose derived bound
/// would require every test preamble type to implement [`Default`].
fn no_preamble_hooks() -> PreambleHooks<TestPreamble> {
    PreambleHooks {
        on_success: None,
        on_failure: None,
        timeout: None,
    }
}

/// Spawn a default application's connection task and return the peer end.
async fn spawn_default_connection(tracker: &TaskTracker) -> std::io::Result<TcpStream> {
    let (client, stream) = connected_pair().await?;
    let app = prepared_default_app().await?;
    spawn_connection_task(
        ConnectionTask {
            stream,
            app,
            hooks: no_preamble_hooks(),
            connection: ActiveConnection::new(),
            shutdown: CancellationToken::new(),
        },
        tracker,
    );
    Ok(client)
}

/// Close the peer and wait for the connection task to finish.
async fn close_peer(mut client: TcpStream, tracker: &TaskTracker) -> std::io::Result<()> {
    client.shutdown().await?;
    drop(client);
    tracker.close();
    tracker.wait().await;
    Ok(())
}

/// The gauge covers a connection that is still waiting for its preamble.
#[test]
fn gauge_covers_a_pending_preamble() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    with_current_thread_recorder(&recorder, async move {
        let tracker = TaskTracker::new();
        let client = spawn_default_connection(&tracker)
            .await
            .expect("spawn pending connection");

        tokio::task::yield_now().await;
        assert_eq!(
            read_active_gauge(&snapshotter),
            1.0,
            "a connection waiting for its preamble must be counted"
        );

        // Close the peer so the pending read fails and the task finishes.
        close_peer(client, &tracker)
            .await
            .expect("close the test peer");

        assert_eq!(
            read_active_gauge(&snapshotter),
            -1.0,
            "the gauge must be released once the task ends"
        );
    })
    .expect("run the pending-preamble scenario");
}

/// The gauge is released when the preamble fails to decode.
#[test]
fn gauge_released_after_preamble_rejection() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    with_current_thread_recorder(&recorder, async move {
        let tracker = TaskTracker::new();
        let mut client = spawn_default_connection(&tracker)
            .await
            .expect("spawn rejected connection");

        client
            .write_all(&OVERSIZED_PREAMBLE)
            .await
            .expect("write oversized preamble");
        close_peer(client, &tracker)
            .await
            .expect("close the test peer");

        assert_eq!(
            read_active_gauge(&snapshotter),
            0.0,
            "a rejected preamble must release the gauge"
        );
    })
    .expect("run the preamble-rejection scenario");
}

/// The gauge is released when a fully handshaken connection closes.
#[test]
fn gauge_released_after_normal_close() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    with_current_thread_recorder(&recorder, async move {
        let tracker = TaskTracker::new();
        let mut client = spawn_default_connection(&tracker)
            .await
            .expect("spawn handshaken connection");

        write_preamble(
            &mut client,
            &TestPreamble {
                id: 7,
                message: String::from("hello"),
            },
        )
        .await
        .expect("write preamble");
        tokio::task::yield_now().await;
        assert_eq!(
            read_active_gauge(&snapshotter),
            1.0,
            "the handshaken connection must stay counted while it reads frames"
        );

        close_peer(client, &tracker)
            .await
            .expect("close the test peer");

        assert_eq!(
            read_active_gauge(&snapshotter),
            -1.0,
            "a clean connection close must release the gauge"
        );
    })
    .expect("run the normal-close scenario");
}

/// A panic while handling the connection still releases the gauge.
#[test]
fn gauge_released_when_connection_task_panics() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    with_current_thread_recorder(&recorder, async move {
        let (mut client, stream) = connected_pair().await.expect("connect test pair");
        let app = Arc::new(
            WireframeApp::<crate::serializer::BincodeSerializer, (), Envelope>::default()
                .on_connection_setup(|| async { panic!("connection setup panic") })
                .expect("install panicking setup callback")
                .prepare()
                .await
                .expect("prepare panicking app"),
        );
        let tracker = TaskTracker::new();
        spawn_connection_task(
            ConnectionTask {
                stream,
                app,
                hooks: PreambleHooks::<()>::default(),
                connection: ActiveConnection::new(),
                shutdown: CancellationToken::new(),
            },
            &tracker,
        );

        // Unit preambles consume no bytes, but the reader still waits for one
        // byte before decoding, so send a spare byte to unblock the handshake.
        client
            .write_all(&PARTIAL_PREAMBLE)
            .await
            .expect("write handshake byte");
        tracker.close();
        tracker.wait().await;

        assert_eq!(
            read_active_gauge(&snapshotter),
            0.0,
            "a panicking connection task must release the gauge"
        );
    })
    .expect("run the panicking-connection scenario");
}

/// Teardown signal raised when a handed-over raw phase future is dropped.
struct RawPhaseTeardown(Arc<AtomicUsize>);

impl Drop for RawPhaseTeardown {
    fn drop(&mut self) { self.0.fetch_add(1, Ordering::SeqCst); }
}

/// Build preamble hooks whose outcome hands the connection to `handler`.
fn handover_hooks<H>(handler: H) -> PreambleHooks<TestPreamble>
where
    H: FnOnce(TcpStream, Vec<u8>) -> futures::future::BoxFuture<'static, ()> + Send + 'static,
{
    let handler_slot = Arc::new(std::sync::Mutex::new(Some(handler)));
    PreambleHooks {
        on_success: Some(PreambleSuccessSlot::Outcome(Arc::new(
            move |_preamble: &TestPreamble, _stream| {
                let handler_for_call = Arc::clone(&handler_slot);
                Box::pin(async move {
                    let handover = handler_for_call
                        .lock()
                        .map_err(|_| std::io::Error::other("handover slot poisoned"))?
                        .take()
                        .ok_or_else(|| std::io::Error::other("handover handler ran twice"))?;
                    Ok(PreambleOutcome::handover(handover))
                })
            },
        ))),
        on_failure: None,
        timeout: None,
    }
}

/// Assert that the peer sees neither data nor a close while a raw phase is
/// pending.
async fn assert_peer_pending(client: &mut TcpStream) {
    let mut probe = [0_u8; 1];
    assert!(
        timeout(Duration::from_millis(100), client.read(&mut probe))
            .await
            .is_err(),
        "the raw phase must keep the connection open"
    );
}

/// Assert that the peer observes EOF once the raw phase is dropped.
async fn assert_peer_closed(client: &mut TcpStream) {
    let mut probe = [0_u8; 1];
    let Ok(closed) = timeout(Duration::from_secs(5), client.read(&mut probe)).await else {
        panic!("the peer must observe the closed connection");
    };
    let Ok(byte_count) = closed else {
        panic!("reading the closed connection must not fail");
    };
    assert_eq!(
        byte_count, 0,
        "dropping the raw phase must close the socket"
    );
}

/// Write the preamble and wait until the handed-over raw phase has started.
async fn start_raw_phase(client: &mut TcpStream, started: &Notify) {
    let written = write_preamble(
        client,
        &TestPreamble {
            id: 11,
            message: String::from("handover"),
        },
    )
    .await;
    assert!(written.is_ok(), "writing the preamble must succeed");
    let started_on_time = timeout(Duration::from_secs(5), started.notified()).await;
    assert!(
        started_on_time.is_ok(),
        "the raw phase must start before the assertion"
    );
    tokio::task::yield_now().await;
}

/// Cancel the raw phase and wait for the tracker to drain.
async fn cancel_and_drain(shutdown: &CancellationToken, tracker: &TaskTracker) {
    shutdown.cancel();
    tracker.close();
    let drained = timeout(Duration::from_secs(5), tracker.wait()).await;
    assert!(
        drained.is_ok(),
        "cancelling the raw phase must let the tracker drain"
    );
}

/// The gauge covers a connection whose raw phase owns the stream.
#[test]
fn gauge_covers_a_raw_phase_handover() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    with_current_thread_recorder(&recorder, async move {
        let (mut client, stream) = connected_pair().await.expect("connect test pair");
        let app = prepared_default_app().await.expect("prepare default app");
        let tracker = TaskTracker::new();
        let shutdown = CancellationToken::new();
        let teardowns = Arc::new(AtomicUsize::new(0));
        let started = Arc::new(Notify::new());

        let teardowns_in_handler = Arc::clone(&teardowns);
        let started_in_handler = Arc::clone(&started);
        let hooks = handover_hooks(move |handed_over_stream, _unread| {
            let teardowns_for_handler = Arc::clone(&teardowns_in_handler);
            let started_for_handler = Arc::clone(&started_in_handler);
            Box::pin(async move {
                // The raw phase must own the live connection until it is
                // cancelled, or the gauge would cover only a dead socket.
                let _stream = handed_over_stream;
                let _teardown = RawPhaseTeardown(teardowns_for_handler);
                started_for_handler.notify_one();
                std::future::pending::<()>().await;
            })
        });

        spawn_connection_task(
            ConnectionTask {
                stream,
                app,
                hooks,
                connection: ActiveConnection::new(),
                shutdown: shutdown.clone(),
            },
            &tracker,
        );

        start_raw_phase(&mut client, &started).await;

        // The peer must not observe a close while the raw phase is pending;
        // a socket dropped when the handler closure returned would fail here.
        assert_peer_pending(&mut client).await;

        assert_eq!(
            read_active_gauge(&snapshotter),
            1.0,
            "a raw phase owning the stream must keep the connection counted"
        );

        cancel_and_drain(&shutdown, &tracker).await;

        assert_peer_closed(&mut client).await;

        assert_eq!(
            read_active_gauge(&snapshotter),
            -1.0,
            "cancelling the raw phase must release the gauge"
        );
        assert_eq!(
            teardowns.load(Ordering::SeqCst),
            1,
            "the raw phase must be torn down exactly once"
        );
    })
    .expect("run the raw-phase handover scenario");
}
