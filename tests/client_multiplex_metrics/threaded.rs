//! Cross-thread coordination for the multiplex pending-gauge test.
//!
//! Four dedicated OS threads each run a current-thread runtime, register one
//! call, wait at a bounded gate, cancel, and only drop their driver after the
//! caller has inspected the aggregate gauge.

use std::{
    collections::HashSet,
    sync::{Arc, Condvar, Mutex, PoisonError, mpsc},
    thread::ThreadId,
    time::Duration,
};

use bytes::Bytes;
use tokio::{io::duplex, time::timeout};
use wireframe::{
    client::{
        ClientError,
        FrameCorrelation,
        MultiplexConfig,
        MultiplexDriver,
        MultiplexHandle,
        multiplex,
    },
    codec::examples::{FixedHeaderFrame, FixedHeaderFrameCodec},
};

/// Bound every wait so a wedged worker fails instead of hanging the test.
pub(super) const WAIT: Duration = Duration::from_secs(5);
/// Sessions used by the cross-thread scenario.
pub(super) const WORKERS: usize = 4;

/// Readiness or cancellation report from one worker.
type Ready = mpsc::Sender<Result<(), String>>;
/// Handle type used by the threaded scenario.
type WorkerHandle = MultiplexHandle<FixedHeaderFrameCodec, RecordingAdapter>;
/// Driver type used by the threaded scenario.
type WorkerDriver =
    MultiplexDriver<tokio::io::DuplexStream, FixedHeaderFrameCodec, RecordingAdapter>;
/// Call handle used by the threaded scenario.
type WorkerCall = tokio::task::JoinHandle<Result<FixedHeaderFrame, ClientError>>;

/// Adapter that records the OS thread which stamped each key.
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
    type Frame = FixedHeaderFrame;
    type Key = u32;

    fn stamp_key(&self, frame: &mut FixedHeaderFrame, key: &u32) {
        frame.transaction_id = *key;
        self.threads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(std::thread::current().id());
    }

    fn reply_key(&self, frame: &FixedHeaderFrame) -> Option<u32> { Some(frame.transaction_id) }
}

/// A one-shot gate with a bounded wait.
struct Gate {
    /// Set once the gate is released.
    released: Mutex<bool>,
    /// Wakes waiting workers when the gate is released.
    condvar: Condvar,
}

impl Gate {
    /// Build a closed gate.
    const fn new() -> Self {
        Self {
            released: Mutex::new(false),
            condvar: Condvar::new(),
        }
    }

    /// Wait for release, failing instead of blocking forever.
    fn wait(&self) -> Result<(), String> {
        let guard = self.released.lock().unwrap_or_else(PoisonError::into_inner);
        let (released_guard, outcome) = self
            .condvar
            .wait_timeout_while(guard, WAIT, |released| !*released)
            .unwrap_or_else(PoisonError::into_inner);
        drop(released_guard);
        if outcome.timed_out() {
            Err("gate wait timed out".to_owned())
        } else {
            Ok(())
        }
    }

    /// Release every waiter.
    fn release(&self) {
        *self.released.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.condvar.notify_all();
    }
}

/// Coordination handles shared by the main thread and one worker.
struct Coordination {
    /// Readiness report channel.
    ready: Ready,
    /// Cancellation report channel.
    cancelled: Ready,
    /// Gate released when workers may cancel.
    cancel_gate: Arc<Gate>,
    /// Gate released when workers may drop their drivers.
    drop_gate: Arc<Gate>,
}

/// Run four worker sessions, reporting the gauge between the two gates.
///
/// `after_register` runs once every worker has registered and before any
/// cancellation. `after_cancel` runs once every worker has cancelled and
/// before any worker drops its driver. Returns the number of distinct threads
/// that stamped a key.
///
/// # Errors
///
/// Returns the collected worker failures if a worker cannot start, register,
/// cancel or satisfy the bounded gates.
pub(super) fn run(
    mut after_register: impl FnMut(),
    mut after_cancel: impl FnMut(),
) -> Result<usize, String> {
    let threads = Arc::new(Mutex::new(HashSet::new()));
    let (ready_tx, ready_rx) = mpsc::channel();
    let (cancel_tx, cancel_rx) = mpsc::channel();
    let cancel_gate = Arc::new(Gate::new());
    let drop_gate = Arc::new(Gate::new());
    let mut workers = Vec::with_capacity(WORKERS);

    for index in 0..WORKERS {
        let key = u32::try_from(index).map_err(|_| "worker key overflow")?;
        let worker_threads = Arc::clone(&threads);
        let coordination = Coordination {
            ready: ready_tx.clone(),
            cancelled: cancel_tx.clone(),
            cancel_gate: Arc::clone(&cancel_gate),
            drop_gate: Arc::clone(&drop_gate),
        };
        workers.push(std::thread::spawn(move || {
            worker_session(key, worker_threads, coordination)
        }));
    }
    drop(ready_tx);
    drop(cancel_tx);

    let mut failures = collect_reports(&ready_rx, "readiness");
    after_register();
    let distinct = threads.lock().unwrap_or_else(PoisonError::into_inner).len();
    cancel_gate.release();

    failures.extend(collect_reports(&cancel_rx, "cancellation"));
    after_cancel();
    drop_gate.release();

    for worker in workers {
        match worker.join() {
            Ok(Ok(())) => {}
            Ok(Err(error)) => failures.push(format!("worker: {error}")),
            Err(_) => failures.push("worker panicked".to_owned()),
        }
    }
    if failures.is_empty() {
        Ok(distinct)
    } else {
        Err(format!("worker failures: {}", failures.join("; ")))
    }
}

/// Collect every worker report for one phase, bounded by `WAIT` per report.
fn collect_reports(receiver: &mpsc::Receiver<Result<(), String>>, phase: &str) -> Vec<String> {
    let mut failures = Vec::new();
    for _ in 0..WORKERS {
        match receiver.recv_timeout(WAIT) {
            Ok(Ok(())) => {}
            Ok(Err(error)) => failures.push(format!("{phase}: {error}")),
            Err(error) => failures.push(format!("{phase}: {error}")),
        }
    }
    failures
}

/// One worker thread's whole session lifecycle.
fn worker_session(
    key: u32,
    threads: Arc<Mutex<HashSet<ThreadId>>>,
    coordination: Coordination,
) -> Result<(), String> {
    let Coordination {
        ready,
        cancelled,
        cancel_gate,
        drop_gate,
    } = coordination;
    let (runtime, handle, driver, call) = match start_session(key, threads) {
        Ok(parts) => parts,
        Err(error) => {
            let _sent = ready.send(Err(error.clone()));
            return Err(error);
        }
    };
    if ready.send(Ok(())).is_err() {
        return Err("the main thread stopped listening".to_owned());
    }

    if let Err(error) = cancel_gate.wait() {
        let _sent = cancelled.send(Err(error.clone()));
        return Err(error);
    }
    runtime.block_on(async {
        call.abort();
        let _aborted = call.await;
    });
    let released = if handle.pending_count() == 0 {
        Ok(())
    } else {
        Err("queued entry was not released on cancellation".to_owned())
    };
    if cancelled.send(released.clone()).is_err() {
        return Err("the main thread stopped listening".to_owned());
    }
    drop_gate.wait()?;
    drop((handle, driver, runtime));
    released
}

/// Start one current-thread runtime and register `key`'s call.
fn start_session(
    key: u32,
    threads: Arc<Mutex<HashSet<ThreadId>>>,
) -> Result<
    (
        tokio::runtime::Runtime,
        WorkerHandle,
        WorkerDriver,
        WorkerCall,
    ),
    String,
> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    let (handle, driver, call, registered) = runtime.block_on(async {
        let (client, _peer) = duplex(4096);
        let (handle, driver) = multiplex(
            client,
            FixedHeaderFrameCodec::new(1024),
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
        return Err("worker registration timed out".to_owned());
    }
    Ok((runtime, handle, driver, call))
}
