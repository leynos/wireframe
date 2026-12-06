//! Pending-gauge accounting through real multiplexed session transitions.
//!
//! The gauge is process-wide, so this binary installs one recorder and runs a
//! single test. Sequential transitions run on a current-thread runtime, and
//! four sessions register and cancel on four dedicated worker threads.
#![cfg(all(feature = "metrics", not(loom)))]
#![forbid(unsafe_code)]

use std::{
    collections::HashSet,
    error::Error,
    sync::{Arc, Condvar, Mutex, PoisonError, mpsc},
    thread::ThreadId,
    time::Duration,
};

use bytes::{Bytes, BytesMut};
use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, duplex},
    time::timeout,
};
use tokio_util::codec::Encoder;
use wireframe::{
    client::{FrameCorrelation, MultiplexConfig, MultiplexHandle, multiplex},
    codec::{
        FrameCodec,
        examples::{HotlineFrame, HotlineFrameCodec},
    },
    metrics::MULTIPLEX_PENDING,
};

#[path = "common/fallible_assertions/check.rs"]
mod fallible_check;
#[path = "common/fallible_assertions/check_eq.rs"]
mod fallible_check_eq;

use fallible_check::check;
use fallible_check_eq::check_eq;

/// Bound every wait so a routing bug fails instead of hanging.
const WAIT: Duration = Duration::from_secs(5);
/// Bytes in a Hotline frame header.
const HEADER_LEN: usize = 20;
/// Sessions used by the cross-thread scenario.
const WORKERS: usize = 4;
/// Release gate shared by the main thread and every worker.
type Release = Arc<(Mutex<bool>, Condvar)>;
/// Readiness report from one worker.
type Ready = mpsc::Sender<Result<(), String>>;

/// Test-local adapter over the Hotline header's transaction identifier.
#[derive(Clone)]
struct HotlineIds;

impl FrameCorrelation for HotlineIds {
    type Frame = HotlineFrame;
    type Key = u32;

    fn stamp_key(&self, frame: &mut HotlineFrame, key: &u32) { frame.transaction_id = *key; }

    fn reply_key(&self, frame: &HotlineFrame) -> Option<u32> { Some(frame.transaction_id) }
}

/// Adapter that records the OS thread which stamped each key.
///
/// The threaded scenario uses it to prove the gauge received updates from
/// distinct threads.
#[derive(Clone)]
struct RecordingAdapter {
    /// Threads that have stamped a key.
    threads: Arc<Mutex<HashSet<ThreadId>>>,
}

impl RecordingAdapter {
    /// Build an adapter that records into `threads`.
    fn new(threads: Arc<Mutex<HashSet<ThreadId>>>) -> Self { Self { threads } }
}

impl FrameCorrelation for RecordingAdapter {
    type Frame = HotlineFrame;
    type Key = u32;

    fn stamp_key(&self, frame: &mut HotlineFrame, key: &u32) {
        frame.transaction_id = *key;
        self.threads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(std::thread::current().id());
    }

    fn reply_key(&self, frame: &HotlineFrame) -> Option<u32> { Some(frame.transaction_id) }
}

/// Return the current process-wide pending gauge.
fn pending_gauge(snapshotter: &Snapshotter) -> Option<f64> {
    snapshotter
        .snapshot()
        .into_vec()
        .into_iter()
        .find_map(|(key, _, _, value)| {
            if key.key().name() != MULTIPLEX_PENDING {
                return None;
            }
            match value {
                DebugValue::Gauge(total) => Some(total.into_inner()),
                _ => None,
            }
        })
}

#[test]
fn table_transitions_track_the_process_gauge() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    assert!(
        metrics::set_global_recorder(recorder).is_ok(),
        "install the metrics recorder"
    );

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build runtime");
    runtime
        .block_on(scenarios(&snapshotter))
        .expect("sequential gauge accounting");

    threaded_scenario(&snapshotter).expect("cross-thread gauge accounting");
}

/// Exercise queued cancellation, abandonment, completion and settlement.
async fn scenarios(snapshotter: &Snapshotter) -> Result<(), Box<dyn Error>> {
    queued_cancellation(snapshotter).await?;
    abandonment_and_settlement(snapshotter).await?;
    reply_completion(snapshotter).await
}

/// Two sessions accumulate, and queued cancellations release both.
async fn queued_cancellation(snapshotter: &Snapshotter) -> Result<(), Box<dyn Error>> {
    let (client_a, _peer_a) = duplex(4096);
    let (handle_a, driver_a) = multiplex(
        client_a,
        HotlineFrameCodec::new(1024),
        HotlineIds,
        MultiplexConfig::default(),
    );
    let call_a = tokio::spawn({
        let call_handle = handle_a.clone();
        async move { call_handle.call_payload(1, Bytes::from_static(b"a")).await }
    });
    wait_pending(&handle_a, 1).await?;
    check_eq(pending_gauge(snapshotter), Some(1.0), "one queued entry")?;

    let (client_b, _peer_b) = duplex(4096);
    let (handle_b, driver_b) = multiplex(
        client_b,
        HotlineFrameCodec::new(1024),
        HotlineIds,
        MultiplexConfig::default(),
    );
    let call_b = tokio::spawn({
        let call_handle = handle_b.clone();
        async move { call_handle.call_payload(2, Bytes::from_static(b"b")).await }
    });
    wait_pending(&handle_b, 1).await?;
    check_eq(
        pending_gauge(snapshotter),
        Some(2.0),
        "concurrent sessions sum in one gauge",
    )?;

    call_a.abort();
    let _aborted_a = call_a.await;
    check_eq(
        pending_gauge(snapshotter),
        Some(1.0),
        "one queued cancellation releases one entry",
    )?;
    call_b.abort();
    let _aborted_b = call_b.await;
    check_eq(
        pending_gauge(snapshotter),
        Some(0.0),
        "the second queued cancellation releases the last entry",
    )?;

    drop(driver_a);
    drop(driver_b);
    Ok(())
}

/// A published abandonment stays retained until settlement.
async fn abandonment_and_settlement(snapshotter: &Snapshotter) -> Result<(), Box<dyn Error>> {
    let (client, mut peer) = duplex(4096);
    let (handle, driver) = multiplex(
        client,
        HotlineFrameCodec::new(1024),
        HotlineIds,
        MultiplexConfig::default(),
    );
    let driver_task = tokio::spawn(driver.run());
    let call = tokio::spawn({
        let call_handle = handle.clone();
        async move { call_handle.call_payload(3, Bytes::from_static(b"c")).await }
    });
    wait_pending(&handle, 1).await?;
    let mut request = [0_u8; HEADER_LEN + 1];
    timeout(WAIT, peer.read_exact(&mut request)).await??;

    call.abort();
    let _aborted = call.await;
    check_eq(
        pending_gauge(snapshotter),
        Some(1.0),
        "a published abandonment keeps its entry",
    )?;

    handle.close();
    let outcome = timeout(WAIT, driver_task).await??;
    outcome?;
    check_eq(
        pending_gauge(snapshotter),
        Some(0.0),
        "settlement releases the abandoned entry",
    )?;
    Ok(())
}

/// A delivered reply releases its entry.
async fn reply_completion(snapshotter: &Snapshotter) -> Result<(), Box<dyn Error>> {
    let (client, mut peer) = duplex(4096);
    let (handle, driver) = multiplex(
        client,
        HotlineFrameCodec::new(1024),
        HotlineIds,
        MultiplexConfig::default(),
    );
    let driver_task = tokio::spawn(driver.run());
    let call = tokio::spawn({
        let call_handle = handle.clone();
        async move { call_handle.call_payload(4, Bytes::from_static(b"d")).await }
    });
    wait_pending(&handle, 1).await?;
    let mut request = [0_u8; HEADER_LEN + 1];
    timeout(WAIT, peer.read_exact(&mut request)).await??;

    let codec = HotlineFrameCodec::new(1024);
    let mut encoder = codec.encoder();
    let mut buffer = BytesMut::new();
    encoder.encode(
        HotlineFrame {
            transaction_id: 4,
            payload: Bytes::from_static(b"r"),
        },
        &mut buffer,
    )?;
    peer.write_all(&buffer).await?;

    let settled = timeout(WAIT, call).await??;
    let reply = settled?;
    check(
        reply.payload == Bytes::from_static(b"r"),
        "the delivered reply must reach its waiter",
    )?;
    check_eq(
        pending_gauge(snapshotter),
        Some(0.0),
        "a delivered reply releases its entry",
    )?;

    handle.close();
    let outcome = timeout(WAIT, driver_task).await??;
    outcome?;
    Ok(())
}

/// Four dedicated threads register and cancel one session each.
fn threaded_scenario(snapshotter: &Snapshotter) -> Result<(), Box<dyn Error>> {
    let threads = Arc::new(Mutex::new(HashSet::new()));
    let (ready_tx, ready_rx) = mpsc::channel();
    let release: Release = Arc::new((Mutex::new(false), Condvar::new()));
    let mut workers = Vec::with_capacity(WORKERS);

    for index in 0..WORKERS {
        let key = u32::try_from(index).map_err(|_| "worker key overflow")?;
        let worker_threads = Arc::clone(&threads);
        let worker_ready = ready_tx.clone();
        let worker_release = Arc::clone(&release);
        workers.push(std::thread::spawn(move || {
            worker_session(key, worker_threads, &worker_ready, &worker_release)
        }));
    }
    drop(ready_tx);

    let mut failures = Vec::new();
    for _ in 0..WORKERS {
        match ready_rx.recv_timeout(WAIT) {
            Ok(Ok(())) => {}
            Ok(Err(error)) => failures.push(error),
            Err(error) => failures.push(format!("worker readiness: {error}")),
        }
    }

    let gauge = pending_gauge(snapshotter);
    let distinct = threads.lock().unwrap_or_else(PoisonError::into_inner).len();
    release_workers(&release);

    for worker in workers {
        worker.join().map_err(|_| "worker panicked")??;
    }
    if !failures.is_empty() {
        return Err(format!("worker failures: {}", failures.join("; ")).into());
    }
    let expected = f64::from(u32::try_from(WORKERS).unwrap_or(u32::MAX));
    check_eq(
        gauge,
        Some(expected),
        "every worker thread contributes to the gauge",
    )?;
    check_eq(
        distinct,
        WORKERS,
        "each worker registered on its own thread",
    )?;
    check_eq(
        pending_gauge(snapshotter),
        Some(0.0),
        "all worker cancellations release the gauge",
    )?;
    Ok(())
}

/// Release every worker from the cancellation barrier.
fn release_workers(release: &Release) {
    let (lock, cvar) = &**release;
    *lock.lock().unwrap_or_else(PoisonError::into_inner) = true;
    cvar.notify_all();
}

/// One worker thread's whole session lifecycle.
fn worker_session(
    key: u32,
    threads: Arc<Mutex<HashSet<ThreadId>>>,
    ready: &Ready,
    release: &Release,
) -> Result<(), String> {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            let message = error.to_string();
            let _sent = ready.send(Err(message.clone()));
            return Err(message);
        }
    };
    let (handle, driver, call, registered) = runtime.block_on(async {
        let (client, _peer) = duplex(4096);
        let (handle, driver) = multiplex(
            client,
            HotlineFrameCodec::new(1024),
            RecordingAdapter::new(threads),
            MultiplexConfig::default(),
        );
        let call = tokio::spawn({
            let call_handle = handle.clone();
            async move {
                call_handle
                    .call_payload(key, Bytes::from_static(b"x"))
                    .await
            }
        });
        let registered = timeout(WAIT, async {
            while handle.pending_count() != 1 {
                tokio::task::yield_now().await;
            }
        })
        .await;
        (handle, driver, call, registered)
    });
    if registered.is_err() {
        let message = "worker registration timed out".to_owned();
        let _sent = ready.send(Err(message.clone()));
        return Err(message);
    }
    if ready.send(Ok(())).is_err() {
        return Err("the main thread stopped listening".to_owned());
    }

    wait_for_release(release)?;
    runtime.block_on(async {
        call.abort();
        let _aborted = call.await;
    });
    if handle.pending_count() != 0 {
        return Err("queued entry was not released on cancellation".to_owned());
    }
    drop((handle, driver, runtime));
    Ok(())
}

/// Park until the main thread releases the workers.
fn wait_for_release(release: &Release) -> Result<(), String> {
    let (lock, cvar) = &**release;
    let guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
    let (released_guard, outcome) = cvar
        .wait_timeout_while(guard, WAIT, |released| !*released)
        .unwrap_or_else(PoisonError::into_inner);
    drop(released_guard);
    if outcome.timed_out() {
        Err("worker release timed out".to_owned())
    } else {
        Ok(())
    }
}

/// Wait until `handle` retains `expected` entries.
async fn wait_pending(
    handle: &MultiplexHandle<HotlineFrameCodec, HotlineIds>,
    expected: usize,
) -> Result<(), Box<dyn Error>> {
    timeout(WAIT, async {
        while handle.pending_count() != expected {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    Ok(())
}
