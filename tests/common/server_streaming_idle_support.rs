//! Shared helpers for the idle and back-pressure streaming scenarios.
//!
//! Connection setup, producers, and bounded joins live here so the test root
//! states only the behaviour each scenario checks.

use std::{
    sync::{
        Arc,
        Mutex,
        PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use futures::StreamExt;
use tokio::{io::DuplexStream, sync::mpsc, time::sleep};
use wireframe::{
    app::{Envelope, ResponseHandler, WireframeApp},
    response::Response,
    serializer::{BincodeSerializer, Serializer},
    test_helpers::{JoinOutcome, ServerTaskGuard},
};
use wireframe_testing::{TestError, TestResult};

use super::streaming_io::{
    producers::{ProducerHandles, retain_producer},
    request_bytes,
    stream_frames,
    write_frame,
};

/// Route identifier for the idle-stream scenario.
pub(crate) const IDLE_ROUTE: u32 = 40;
/// Route identifier for the deterministic back-pressure scenario.
pub(crate) const BACKPRESSURE_ROUTE: u32 = 41;
/// Route identifier for the paced post-buffer scenario.
pub(crate) const PACED_ROUTE: u32 = 42;
/// Correlation identifier stamped on every request in this module.
pub(crate) const REQUEST_CORRELATION: u64 = 12;
/// Duplex capacity deliberately smaller than one response frame.
pub(crate) const DUPLEX_CAPACITY: usize = 8;
/// Maximum frame length used by the in-memory transport.
pub(crate) const MAX_FRAME_LENGTH: usize = 2048;
/// Number of frames the producer attempts to send.
pub(crate) const FRAME_COUNT: u8 = 3;
/// Number of frames the paced producer sends after a buffered request.
pub(crate) const PACED_FRAME_COUNT: u8 = 2;
/// Time allowed for the transport to apply back-pressure.
pub(crate) const BACKPRESSURE_SETTLE: Duration = Duration::from_millis(150);
/// Upper bound for a bounded state change on a loaded runner.
pub(crate) const STATE_TIMEOUT: Duration = Duration::from_secs(5);
/// Pause between paced producer sends, longer than the idle grace.
///
/// A response that is still observed tolerates this pause. A response that
/// inherited a stale unobservable signal is cancelled at the grace instead, so
/// the test distinguishes the two.
pub(crate) const PACED_SEND_PAUSE: Duration = Duration::from_secs(60);
/// Upper bound for a connection that must release after a peer leaves.
///
/// Comfortably longer than the half-close grace so the assertion fails on a
/// pinned connection rather than a slow one.
pub(crate) const CONNECTION_SETTLE: Duration = Duration::from_secs(120);

/// Take-once slot keeping an idle stream's sender alive.
pub(crate) type IdleSender = Arc<Mutex<Option<mpsc::Sender<Envelope>>>>;

/// Wait until `condition` holds, failing after `timeout`.
///
/// A loaded runner may not have reached the expected state by the time a fixed
/// sleep ends. Polling turns that race into a bounded wait while still failing
/// when the state never arrives.
pub(crate) async fn wait_until(
    limit: Duration,
    condition: impl Fn() -> bool,
    message: &str,
) -> TestResult {
    let deadline = tokio::time::Instant::now() + limit;
    while !condition() {
        if tokio::time::Instant::now() >= deadline {
            return Err(TestError::Msg(message.to_owned()));
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    Ok(())
}

/// Number of producer sends recorded so far.
pub(crate) fn send_count(results: &Arc<Mutex<Vec<bool>>>) -> usize {
    results.lock().unwrap_or_else(PoisonError::into_inner).len()
}

/// Wait until the producer has recorded at least `count` sends.
pub(crate) async fn wait_for_sends(
    results: &Arc<Mutex<Vec<bool>>>,
    count: usize,
    message: &str,
) -> TestResult {
    wait_until(STATE_TIMEOUT, || send_count(results) >= count, message).await
}

/// Require `condition`, reporting `message` as the test failure otherwise.
pub(crate) fn ensure(condition: bool, message: impl Into<String>) -> TestResult {
    if condition {
        Ok(())
    } else {
        Err(TestError::Msg(message.into()))
    }
}

/// Handle a request by installing a channel that never produces a frame.
pub(crate) fn idle_handler(installed: IdleSender) -> ResponseHandler<Envelope> {
    Arc::new(move |_request: &Envelope, _| {
        let sender_slot = Arc::clone(&installed);
        Box::pin(async move {
            let (sender, response) = Response::with_channel(1);
            let mut slot = sender_slot.lock().unwrap_or_else(PoisonError::into_inner);
            *slot = Some(sender);
            response
        })
    })
}

/// Handle a request by streaming frames through a response channel.
///
/// `pause` holds the producer still before every frame. A pause longer than
/// the idle grace only stays inside the budget while the peer is still
/// observable, which is what the post-buffer scenario checks.
pub(crate) fn producer_handler(
    send_results: Arc<Mutex<Vec<bool>>>,
    producers: ProducerHandles,
    frame_count: u8,
    pause: Option<Duration>,
) -> ResponseHandler<Envelope> {
    Arc::new(move |_request: &Envelope, _| {
        let results = Arc::clone(&send_results);
        let handles = Arc::clone(&producers);
        Box::pin(async move {
            let (sender, response) = Response::with_channel(1);
            let producer = tokio::spawn(stream_frames(sender, results, frame_count, pause));
            retain_producer(&handles, producer);
            response
        })
    })
}

/// Decode one outbound frame payload into its envelope.
pub(crate) fn decode_envelope(bytes: &[u8]) -> TestResult<Envelope> {
    let (envelope, consumed) = BincodeSerializer
        .deserialize::<Envelope>(bytes)
        .map_err(|error| TestError::Msg(format!("deserialize frame: {error}")))?;
    ensure(
        consumed == bytes.len(),
        format!(
            "trailing bytes after envelope: consumed {consumed} of {}",
            bytes.len()
        ),
    )?;
    Ok(envelope)
}

/// Wait until the handler has installed its pending stream.
pub(crate) async fn wait_for_installed_stream(installed: &IdleSender) -> TestResult {
    wait_until(
        STATE_TIMEOUT,
        || {
            installed
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_some()
        },
        "handler did not install the pending stream",
    )
    .await
}

/// Complete an installed idle stream so the connection can dispatch again.
pub(crate) fn complete_installed_stream(installed: &IdleSender) -> TestResult {
    let sender = installed
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
        .ok_or("no stream is installed")?;
    // Dropping the sender closes the channel, so the response completes.
    drop(sender);
    Ok(())
}

/// A prepared idle-stream connection under test.
pub(crate) struct IdleConnection {
    /// Client end of the duplex transport.
    pub(crate) client: DuplexStream,
    /// Guarded server task driving the prepared connection.
    pub(crate) connection: ServerTaskGuard<std::io::Result<()>>,
    /// Number of teardown hook invocations.
    pub(crate) teardowns: Arc<AtomicUsize>,
    /// Slot holding the pending stream's sender.
    pub(crate) installed: IdleSender,
}

/// Build an idle-stream app, prepare it, and spawn its connection.
///
/// Both idle-stream scenarios need the same app wiring, so it lives here
/// rather than being repeated in each test.
pub(crate) async fn spawn_idle_connection() -> TestResult<IdleConnection> {
    let teardowns = Arc::new(AtomicUsize::new(0));
    let installed: IdleSender = Arc::new(Mutex::new(None));
    let teardown_counter = Arc::clone(&teardowns);
    let app = WireframeApp::<BincodeSerializer, (), Envelope>::default()
        .route_response(IDLE_ROUTE, idle_handler(Arc::clone(&installed)))?
        .on_connection_setup(|_| async {})?
        .on_connection_teardown(move |()| {
            let counter = Arc::clone(&teardown_counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
            }
        })?;
    let prepared = app
        .prepare()
        .await
        .map_err(|error| TestError::Msg(format!("prepare app: {error}")))?;

    let (client, server) = tokio::io::duplex(DUPLEX_CAPACITY);
    let connection = ServerTaskGuard::new(tokio::spawn(async move {
        prepared.handle_connection_result(server).await
    }));
    Ok(IdleConnection {
        client,
        connection,
        teardowns,
        installed,
    })
}

/// Abort and await a connection guard that is still held.
pub(crate) async fn abort_idle_connection(
    connection: &mut Option<ServerTaskGuard<std::io::Result<()>>>,
) {
    if let Some(guard) = connection.take() {
        let _cleanup = guard.abort_and_join().await;
    }
}

/// Convert a bounded connection join into a test outcome.
pub(crate) fn connection_outcome(
    outcome: JoinOutcome<std::io::Result<()>>,
) -> TestResult<std::io::Result<()>> {
    match outcome {
        JoinOutcome::Finished(result) => Ok(result),
        JoinOutcome::Failed(error) => {
            Err(TestError::Msg(format!("connection task failed: {error}")))
        }
        JoinOutcome::TimedOut => Err(TestError::Msg(format!(
            "connection cleanup did not finish within {CONNECTION_SETTLE:?}"
        ))),
    }
}

/// Join the prepared connection, reporting a task panic as a test error.
pub(crate) async fn finish_idle_connection(
    connection: ServerTaskGuard<std::io::Result<()>>,
) -> TestResult<std::io::Result<()>> {
    connection_outcome(connection.join_within(CONNECTION_SETTLE).await)
}

/// A connection wired with an idle route and a paced streaming route.
pub(crate) struct PacedConnection {
    /// Client end of the duplex transport.
    pub(crate) client: DuplexStream,
    /// Guarded server task driving the prepared connection.
    pub(crate) connection: ServerTaskGuard<std::io::Result<()>>,
    /// Slot holding the idle response's pending sender.
    pub(crate) installed: IdleSender,
    /// Producer tasks the paced route spawns.
    pub(crate) producers: ProducerHandles,
}

/// Build the two-route app used by the post-buffer scenario and spawn it.
pub(crate) async fn spawn_paced_connection() -> TestResult<PacedConnection> {
    let send_results = Arc::new(Mutex::new(Vec::new()));
    let producers: ProducerHandles = Arc::new(Mutex::new(Vec::new()));
    let installed: IdleSender = Arc::new(Mutex::new(None));
    let app = WireframeApp::<BincodeSerializer, (), Envelope>::default()
        .route_response(IDLE_ROUTE, idle_handler(Arc::clone(&installed)))?
        .route_response(
            PACED_ROUTE,
            producer_handler(
                Arc::clone(&send_results),
                Arc::clone(&producers),
                PACED_FRAME_COUNT,
                Some(PACED_SEND_PAUSE),
            ),
        )?;
    let prepared = app
        .prepare()
        .await
        .map_err(|error| TestError::Msg(format!("prepare app: {error}")))?;
    let (client, server) = tokio::io::duplex(DUPLEX_CAPACITY);
    let connection = ServerTaskGuard::new(tokio::spawn(async move {
        prepared.handle_connection_result(server).await
    }));
    Ok(PacedConnection {
        client,
        connection,
        installed,
        producers,
    })
}

/// Queue both requests and let the second be buffered behind the idle response.
pub(crate) async fn queue_behind_idle_response(
    client: &mut DuplexStream,
    installed: &IdleSender,
) -> TestResult {
    // Both requests are queued before the first response is installed, so the
    // second is already readable when the first dispatch stops polling the read
    // half. Writing it later would race the idle response's completion, and the
    // frame would then be read by the next dispatch instead of being buffered.
    write_frame(client, &request_bytes(IDLE_ROUTE, REQUEST_CORRELATION)?).await?;
    write_frame(client, &request_bytes(PACED_ROUTE, REQUEST_CORRELATION)?).await?;
    wait_for_installed_stream(installed).await?;
    // Let the connection task re-poll its select with the queued frame before
    // the idle response is completed. Completing it first would let the
    // handling future win the biased select, and the frame would then be read
    // by the next dispatch instead of being buffered behind this one.
    sleep(STATE_TIMEOUT).await;
    complete_installed_stream(installed)
}

/// Read `count` response frames and return their payloads in order.
pub(crate) async fn read_payloads<S>(frames: &mut S, count: u8) -> TestResult<Vec<Vec<u8>>>
where
    S: futures::Stream<Item = Result<Bytes, std::io::Error>> + Unpin,
{
    let mut payloads = Vec::new();
    for _ in 0..count {
        let frame = frames
            .next()
            .await
            .transpose()
            .map_err(|error| TestError::Msg(format!("read response frame: {error}")))?
            .ok_or("the response ended early")?;
        payloads.push(decode_envelope(&frame)?.payload_bytes().to_vec());
    }
    Ok(payloads)
}
