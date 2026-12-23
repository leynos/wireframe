//! Expiry of a streaming assembly during a connection read wait.
//!
//! The connection loop purges at the start of a step and waits for the next
//! frame only until the earliest assembly deadline. This test drives a real
//! prepared connection over an in-memory transport that signals every read
//! poll, proving the loop is waiting on the transport when the deadline
//! passes. The read wait must wake, fail the body exactly once, and a
//! continuation that arrives afterwards must not produce a second attempt.

#![forbid(unsafe_code)]

use std::{
    error::Error,
    io,
    num::NonZeroUsize,
    pin::Pin,
    sync::{
        Arc,
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use tokio::{
    io::{AsyncRead, AsyncWrite, DuplexStream, ReadBuf},
    sync::Notify,
    time::timeout,
};
use tokio_util::codec::{Framed, LengthDelimitedCodec};
use wireframe::{
    app::{Envelope, StreamingHandler, WireframeApp},
    fragment::FragmentationConfig,
    message_assembler::MessageKey,
    request::{RequestBodyStream, RequestParts},
    serializer::{BincodeSerializer, Serializer},
    test_helpers::{self, JoinOutcome, ServerTaskGuard, TestAssembler},
};
use wireframe_testing::{LoggerHandle, logger};

const ROUTE: u32 = 92;
const BUFFER_CAPACITY: usize = 512;
const CORRELATION_ID: Option<u64> = Some(31);
const WAIT: Duration = Duration::from_secs(2);
// Assembly expiry uses the real standard-library clock. Leave scheduling
// margin for first-chunk admission before testing expiry during the read wait.
const DEADLINE: Duration = Duration::from_secs(1);

type TestResult<T = ()> = Result<T, Box<dyn Error + Send + Sync>>;

/// Transport wrapper that reports when the loop parks with no frame ready.
struct NotifyingStream {
    /// Wrapped transport half.
    inner: DuplexStream,
    /// Signalled when a read poll returns `Pending` after the first chunk.
    idle: Arc<Notify>,
    /// Number of idle read polls after the first chunk.
    idle_polls: Arc<AtomicUsize>,
    /// Whether the handler has received the first chunk.
    first_chunk_delivered: Arc<AtomicBool>,
}

impl AsyncRead for NotifyingStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let polled = Pin::new(&mut self.inner).poll_read(cx, buf);
        if polled.is_pending() && self.first_chunk_delivered.load(Ordering::SeqCst) {
            self.idle_polls.fetch_add(1, Ordering::SeqCst);
            self.idle.notify_waiters();
        }
        polled
    }
}

impl AsyncWrite for NotifyingStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// Handler that signals the first chunk and records every body error kind.
///
/// It keeps polling after an error so a second delivery attempt would be
/// recorded rather than hidden by an early return.
fn expiry_observer(
    error_kinds: Arc<Mutex<Vec<io::ErrorKind>>>,
    first_chunk_seen: Arc<Notify>,
    first_chunk_delivered: Arc<AtomicBool>,
) -> StreamingHandler {
    Arc::new(
        move |_parts: RequestParts, mut body: RequestBodyStream, _| {
            let shared_kinds = Arc::clone(&error_kinds);
            let chunk_signal = Arc::clone(&first_chunk_seen);
            let delivered = Arc::clone(&first_chunk_delivered);
            Box::pin(async move {
                let mut signal_slot = Some(chunk_signal);
                while let Some(item) = body.next().await {
                    match item {
                        Ok(_) => mark_first_chunk(&delivered, &mut signal_slot),
                        Err(error) => record_error(&shared_kinds, &error),
                    }
                }
                None
            })
        },
    )
}

/// Flag the first delivered chunk and signal its observer once.
fn mark_first_chunk(delivered: &AtomicBool, ready: &mut Option<Arc<Notify>>) {
    delivered.store(true, Ordering::SeqCst);
    if let Some(notify) = ready.take() {
        notify.notify_one();
    }
}

/// Record one body error kind.
fn record_error(observed: &Mutex<Vec<io::ErrorKind>>, error: &io::Error) {
    if let Ok(mut kinds) = observed.lock() {
        kinds.push(error.kind());
    }
}

/// Serialize and send one assembly payload on the client.
async fn send_assembly(
    client: &mut Framed<DuplexStream, LengthDelimitedCodec>,
    payload: &[u8],
) -> TestResult {
    let envelope = Envelope::new(ROUTE, CORRELATION_ID, payload.to_vec());
    let frame = BincodeSerializer.serialize(&envelope)?;
    client.send(Bytes::from(frame)).await?;
    Ok(())
}

/// Require the deadline wake to have reported exactly one fresh eviction.
///
/// The event is emitted only where a reporting purge hands evicted streaming
/// identities to the connection loop, with the counts it observed. A read-wait
/// deadline wake evicts the body itself, so the record carries one fresh
/// eviction and no deferred identity from an admission sweep.
fn assert_deadline_purge_reported(log: &mut LoggerHandle) -> TestResult {
    let mut reported = false;
    while let Some(record) = log.pop() {
        reported |= is_deadline_purge(record.args());
    }
    if reported {
        Ok(())
    } else {
        Err("the deadline wake never reported the evicted streaming body".into())
    }
}

/// Whether a captured record is the deadline purge's one-eviction report.
///
/// The record must name the eviction count and the absence of a deferred
/// identity, so a later admission sweep's report cannot satisfy it.
fn is_deadline_purge(args: &str) -> bool {
    [
        "streaming message assemblies expired",
        "newly_evicted=1",
        "deferred=0",
    ]
    .iter()
    .all(|needle| args.contains(needle))
}

/// Wait until the loop has parked on the reader more than `after` times.
async fn wait_for_read_wait(idle: &Notify, idle_polls: &AtomicUsize, after: usize) -> TestResult {
    timeout(WAIT, async {
        while idle_polls.load(Ordering::SeqCst) <= after {
            let _observed = timeout(Duration::from_millis(10), idle.notified()).await;
        }
    })
    .await
    .map_err(|_| "the loop never parked on the reader")?;
    Ok(())
}

/// Wait until the handler has recorded at least one body error.
async fn wait_for_a_recorded_error(observed: &Mutex<Vec<io::ErrorKind>>) -> TestResult {
    timeout(WAIT, async {
        loop {
            if !observed
                .lock()
                .map_err(|_| "observed kinds poisoned")?
                .is_empty()
            {
                return Ok::<(), String>(());
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .map_err(|_| "the body never recorded an error")??;
    Ok(())
}

/// Shared observations used by the continuation scenario.
struct ContinuationProbe {
    /// Captured log records for the deadline purge assertion.
    log: LoggerHandle,
    /// Body error kinds recorded by the handler.
    observed: Arc<Mutex<Vec<io::ErrorKind>>>,
    /// Signal that the handler received the first chunk.
    first_chunk_seen: Arc<Notify>,
    /// Signal that the loop parked on an idle read.
    idle: Arc<Notify>,
    /// Number of idle read polls after the first chunk.
    idle_polls: Arc<AtomicUsize>,
}

/// Drive the first chunk, expiry, and late continuation through one connection.
async fn run_continuation_body(
    probe: &mut ContinuationProbe,
    client: &mut Framed<DuplexStream, LengthDelimitedCodec>,
) -> TestResult {
    let first = test_helpers::first_frame_payload(MessageKey(1), b"alpha", false, None)?;
    // Clear before the frame so the deadline purge's own record is captured.
    probe.log.clear();
    send_assembly(client, &first).await?;
    timeout(WAIT, probe.first_chunk_seen.notified())
        .await
        .map_err(|_| {
            format!(
                "the handler never received the first chunk; observed={:?}",
                probe.observed.lock(),
            )
        })?;

    // The loop has delivered the first chunk; wait until it parks on the
    // reader, which is the read wait the deadline must pass during.
    wait_for_read_wait(&probe.idle, &probe.idle_polls, 0).await?;
    // The wait is bounded by the assembly deadline, so the loop wakes without
    // any further frame and fails the body itself.
    wait_for_a_recorded_error(&probe.observed).await?;
    assert_deadline_purge_reported(&mut probe.log)?;

    let idle_before_continuation = probe.idle_polls.load(Ordering::SeqCst);
    // The continuation arrives after the body was evicted. It must be read
    // without producing a second body error.
    let last = test_helpers::continuation_frame_payload(MessageKey(1), 1.into(), b"beta", true)?;
    send_assembly(client, &last).await?;

    // The step that handled the continuation ends by parking on the reader
    // again. A parking beyond the pre-continuation count proves the late frame
    // was processed, and any duplicate notification would surface as a second
    // recorded error.
    wait_for_read_wait(&probe.idle, &probe.idle_polls, idle_before_continuation).await?;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let kinds = probe
        .observed
        .lock()
        .map_err(|_| "observed kinds poisoned")?
        .clone();
    if kinds != [io::ErrorKind::TimedOut] {
        return Err(format!("the body must receive exactly one timeout, got {kinds:?}").into());
    }
    Ok(())
}

/// A continuation after a deadline that passed during the read wait times out.
#[tokio::test]
async fn a_continuation_after_the_read_wait_times_out_once() -> TestResult {
    let log = logger();
    let observed = Arc::new(Mutex::new(Vec::new()));
    let first_chunk_seen = Arc::new(Notify::new());
    let idle = Arc::new(Notify::new());
    let idle_polls = Arc::new(AtomicUsize::new(0));
    let first_chunk_delivered = Arc::new(AtomicBool::new(false));

    let message_cap = NonZeroUsize::new(1_048_576).ok_or("the message cap must be non-zero")?;
    let config = FragmentationConfig::for_frame_budget(BUFFER_CAPACITY, message_cap, DEADLINE)
        .ok_or("the frame budget is too small for fragmentation")?;
    let app: WireframeApp = WireframeApp::new()?
        .buffer_capacity(BUFFER_CAPACITY)
        .read_timeout_ms(60_000)
        .fragmentation(Some(config))
        .with_message_assembler(TestAssembler)
        .streaming_route(
            ROUTE,
            expiry_observer(
                Arc::clone(&observed),
                Arc::clone(&first_chunk_seen),
                Arc::clone(&first_chunk_delivered),
            ),
        )?;

    let codec = app.length_codec();
    let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
    let server_transport = NotifyingStream {
        inner: server_stream,
        idle: Arc::clone(&idle),
        idle_polls: Arc::clone(&idle_polls),
        first_chunk_delivered: Arc::clone(&first_chunk_delivered),
    };
    let prepared = app.prepare().await?;
    let server = ServerTaskGuard::new(tokio::spawn(async move {
        prepared.handle_connection_result(server_transport).await
    }));
    let mut client = Framed::new(client_stream, codec);
    let mut probe = ContinuationProbe {
        log,
        observed,
        first_chunk_seen,
        idle,
        idle_polls,
    };

    let ((), outcome) = server
        .run_and_join_within(WAIT, async move {
            run_continuation_body(&mut probe, &mut client).await?;
            drop(client);
            Ok::<_, Box<dyn Error + Send + Sync>>(())
        })
        .await?;
    match outcome {
        JoinOutcome::Finished(result) => {
            result.map_err(|error| format!("the connection failed: {error}"))?;
        }
        JoinOutcome::Failed(error) => {
            return Err(format!("the connection task failed: {error}").into());
        }
        JoinOutcome::TimedOut => {
            return Err("the connection did not end within the bound".into());
        }
    }
    Ok(())
}
