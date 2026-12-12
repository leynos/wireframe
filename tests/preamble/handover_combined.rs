//! Combined hand-over scenario: bytes, accounting, cancellation, teardown.
//!
//! The test drives the hand-over branch of `WireframeServer` in
//! `src/server/connection_spawner.rs`. It checks the handshake reply, exact
//! raw-byte delivery with no duplicate left on the socket, the active gauge
//! while the runner owns the stream, cancellation by server stop, and one
//! teardown after drain.

use std::{
    io,
    sync::{
        Arc,
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use futures::FutureExt;
use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    runtime::Builder,
    sync::oneshot,
    time::timeout,
};
use wireframe::{
    app::WireframeApp,
    metrics::CONNECTIONS_ACTIVE,
    server::{PreambleOutcome, RawPhaseHandler, RawPhaseTeardown, ServerShutdown, WireframeServer},
};
use wireframe_testing::{TestResult, unused_listener, wait_for_server_readiness};

use super::{HotlinePreamble, RAW_BYTES, STEP_TIMEOUT};

/// Signals when the raw runner future is dropped.
struct RunnerDrop(Arc<AtomicUsize>);

impl Drop for RunnerDrop {
    fn drop(&mut self) { self.0.fetch_add(1, Ordering::SeqCst); }
}

/// Bytes the peer appends after the raw payload as an end marker.
const RAW_TERMINATOR: &[u8] = b"END";

/// Read the handed-over prefix and the rest of the socket up to the marker.
///
/// Reading stops only at the marker, so a duplicate copy of the payload
/// between the expected bytes and the marker shows up in the returned
/// sequence and fails the assertion.
async fn collect_raw(stream: &mut TcpStream, unread: Vec<u8>) -> Option<Vec<u8>> {
    let expected = RAW_BYTES.len() + RAW_TERMINATOR.len();
    let mut all = unread;
    while !all.ends_with(RAW_TERMINATOR) {
        if all.len() >= expected {
            return Some(all);
        }
        let mut next = [0_u8; 1];
        match stream.read(&mut next).await {
            Ok(0) | Err(_) => return None,
            Ok(read) => all.extend(next.into_iter().take(read)),
        }
    }
    Some(all)
}

/// Runner used by the combined scenario.
fn combined_runner(
    observed: Arc<Mutex<Option<oneshot::Sender<Vec<u8>>>>>,
    runner_drops: Arc<AtomicUsize>,
) -> RawPhaseHandler {
    Box::new(move |mut stream, unread| {
        let observed_for_future = Arc::clone(&observed);
        let drop_counter_for_future = Arc::clone(&runner_drops);
        Box::pin(async move {
            let _drop_guard = RunnerDrop(drop_counter_for_future);
            let Some(all) = collect_raw(&mut stream, unread).await else {
                return;
            };
            if let Ok(mut guard) = observed_for_future.lock()
                && let Some(tx) = guard.take()
            {
                let _sent = tx.send(all);
            }
            std::future::pending::<()>().await;
        })
    })
}

/// Teardown used by the combined scenario.
fn combined_teardown(teardowns: Arc<AtomicUsize>) -> RawPhaseTeardown {
    Box::new(move || {
        let counter = Arc::clone(&teardowns);
        Box::pin(async move {
            counter.fetch_add(1, Ordering::SeqCst);
        })
    })
}

/// Framed setup probe: reaching it means routing ran for a hand-over.
///
/// Setup is expected never to run, so the probe panics when called. It returns
/// a ready future because the setup hook takes a future-returning callback.
fn framed_setup_probe() -> std::future::Ready<()> {
    panic!("framed setup must not run");
}

/// Spawn a server whose hand-over reports bytes, runner drops, and teardown.
async fn spawn_combined_server(
    observed_slot: Arc<Mutex<Option<oneshot::Sender<Vec<u8>>>>>,
    runner_drops: Arc<AtomicUsize>,
    teardowns: Arc<AtomicUsize>,
) -> TestResult<(std::net::SocketAddr, ServerShutdown)> {
    let server = WireframeServer::new(|| -> WireframeApp {
        // Annotate the default app so inference settles the connection-state
        // type before the setup hook changes it.
        let app: WireframeApp = WireframeApp::default();
        // Hook installation currently cannot fail. This helper is not a test,
        // so fall back to the plain app instead of panicking.
        app.on_connection_setup(|_| framed_setup_probe())
            .unwrap_or_default()
    })
    .workers(1)
    .with_preamble::<HotlinePreamble>()
    .on_preamble_decode_outcome(move |_preamble, stream| {
        let observed = Arc::clone(&observed_slot);
        let drop_counter = Arc::clone(&runner_drops);
        let teardown = Arc::clone(&teardowns);
        async move {
            stream.write_all(b"GO").await?;
            Ok(PreambleOutcome::handover_with_teardown(
                combined_runner(observed, drop_counter),
                combined_teardown(teardown),
            ))
        }
        .boxed()
    });

    let listener = unused_listener()?;
    let bound = server.bind_existing_listener(listener)?;
    let addr = bound
        .local_addr()
        .ok_or_else(|| io::Error::other("server local address missing"))?;
    let (ready_tx, ready_rx) = oneshot::channel();
    let shutdown = bound.ready_signal(ready_tx).spawn().await?;
    wait_for_server_readiness(ready_rx).await?;
    Ok((addr, shutdown))
}

/// Read the active-connection gauge from a drained snapshot.
fn gauge_value(snapshotter: &Snapshotter) -> Option<f64> {
    snapshotter
        .snapshot()
        .into_vec()
        .into_iter()
        .find_map(|(key, _, _, value)| {
            if key.key().name() != CONNECTIONS_ACTIVE {
                return None;
            }
            match value {
                DebugValue::Gauge(reading) => Some(*reading),
                _ => None,
            }
        })
}

/// Run `body` on a current-thread runtime with `recorder` installed.
fn run_in_recorder<T>(
    recorder: &DebuggingRecorder,
    body: impl std::future::Future<Output = T>,
) -> io::Result<T> {
    ::metrics::with_local_recorder(recorder, || {
        let runtime = Builder::new_current_thread().enable_all().build()?;
        Ok(runtime.block_on(body))
    })
}

/// Read the outcome callback's selector reply from the peer.
async fn read_selector(stream: &mut TcpStream) {
    let mut selector = [0_u8; 2];
    let read = timeout(STEP_TIMEOUT, stream.read_exact(&mut selector)).await;
    assert!(read.is_ok(), "the selector reply must arrive");
    let arrived = read.ok().and_then(Result::ok);
    assert!(arrived.is_some(), "read the selector reply");
    assert_eq!(
        selector, *b"GO",
        "the outcome callback must write its selector reply"
    );
}

/// Bytes arrive once, the connection stays counted, and teardown drains.
#[test]
fn combined_handover_delivers_bytes_and_cancels_with_teardown() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    run_in_recorder(&recorder, async {
        let (observed_tx, observed_rx) = oneshot::channel::<Vec<u8>>();
        let observed_slot = Arc::new(Mutex::new(Some(observed_tx)));
        let runner_drops = Arc::new(AtomicUsize::new(0));
        let teardowns = Arc::new(AtomicUsize::new(0));
        let (addr, shutdown) = spawn_combined_server(
            Arc::clone(&observed_slot),
            Arc::clone(&runner_drops),
            Arc::clone(&teardowns),
        )
        .await
        .expect("spawn the combined hand-over server");

        let mut stream = TcpStream::connect(addr).await.expect("connect the peer");
        let mut bytes = b"TRTPHOTL\x00\x01\x00\x02".to_vec();
        bytes.extend_from_slice(RAW_BYTES);
        bytes.extend_from_slice(RAW_TERMINATOR);
        stream
            .write_all(&bytes)
            .await
            .expect("write the preamble and raw bytes");

        read_selector(&mut stream).await;

        let observed = timeout(STEP_TIMEOUT, observed_rx)
            .await
            .expect("the raw phase must receive the bytes")
            .expect("raw byte signal");
        let mut expected = RAW_BYTES.to_vec();
        expected.extend_from_slice(RAW_TERMINATOR);
        assert_eq!(
            observed, expected,
            "the raw phase must receive the post-preamble bytes exactly once, with no duplicate \
             copy left on the socket"
        );
        assert_eq!(
            gauge_value(&snapshotter),
            Some(1.0),
            "the raw phase must keep the connection counted"
        );

        shutdown.stop();
        timeout(STEP_TIMEOUT, shutdown.drained())
            .await
            .expect("server shutdown must cancel the raw phase")
            .expect("drain the server");
        assert_eq!(
            runner_drops.load(Ordering::SeqCst),
            1,
            "shutdown must drop the pending runner exactly once"
        );
        assert_eq!(
            teardowns.load(Ordering::SeqCst),
            1,
            "the separate teardown must run exactly once after cancellation"
        );
        assert_eq!(
            gauge_value(&snapshotter),
            Some(-1.0),
            "the drained teardown must release the gauge"
        );
    })
    .expect("run the combined hand-over scenario");
}
