//! A graceful close requested while a streaming handler is still running.
//!
//! The handler was admitted before the close, so the close must let it finish
//! and write its reply, while the body it was reading ends with an error
//! because no further frame is read. These tests drive the production
//! connection loop over one in-memory transport with the clock paused, so the
//! close's deadline is reached exactly and never waited for in real time.

use std::{
    io,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use bytes::Bytes;
use futures::StreamExt;
use tokio::{io::AsyncWriteExt, sync::Notify, time::Instant};
use wireframe_testing::{TestError, TestResult};

use super::watch_support::{
    App,
    DUPLEX_CAPACITY,
    Scenario,
    bounded,
    ensure,
    open_body,
    read_reply,
    spawn_connection,
    spawn_connection_buffering,
    spawn_stoppable_connection,
};
use crate::{
    app::{StreamingHandler, WireframeApp},
    close::{CloseMode, CloseOutcome, CloseRequest},
    connection::PEER_CLOSED_RESPONSE_GRACE,
    push::PushHandle,
    request::{RequestBodyStream, RequestParts},
    session::SessionRegistry,
    test_helpers::TestAssembler,
};

/// Route whose streaming handler holds the dispatch slot open.
const LIVE_ROUTE: u32 = 80;
/// Message key of the live streaming body.
const LIVE_KEY: u64 = 51;
/// Deadline the graceful close is given.
const DEADLINE: Duration = Duration::from_secs(60);

/// What the close's terminal exchange observed on the handler's body.
#[derive(Clone, Default)]
struct BodyEnd {
    /// Error kind the body ended with, once the handler read that far.
    kind: Arc<Mutex<Option<io::ErrorKind>>>,
    /// Notified once the handler has observed the body's ending.
    observed: Arc<Notify>,
}

impl BodyEnd {
    /// The error kind the handler observed, if it observed one.
    fn kind(&self) -> Option<io::ErrorKind> {
        *self.kind.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Read a body to its end, recording the error kind that ended it.
///
/// A close ends the admitted body with an error, so reading to the end proves
/// the handler sees `ConnectionAborted` rather than a clean end of stream.
async fn observe_body_end(mut body: RequestBodyStream, observed: &BodyEnd) {
    while let Some(item) = body.next().await {
        if let Err(error) = item {
            *observed.kind.lock().unwrap_or_else(PoisonError::into_inner) = Some(error.kind());
            observed.observed.notify_one();
            return;
        }
    }
}

/// Handler that reads its body to its end, then waits to be released.
fn releasable_handler(
    started: Arc<Notify>,
    release: Arc<Notify>,
    body_end: BodyEnd,
) -> StreamingHandler {
    Arc::new(move |_parts: RequestParts, body: RequestBodyStream, _| {
        let start_signal = Arc::clone(&started);
        let release_signal = Arc::clone(&release);
        let observed = body_end.clone();
        Box::pin(async move {
            start_signal.notify_one();
            observe_body_end(body, &observed).await;
            release_signal.notified().await;
            Some(Bytes::from_static(b"live"))
        })
    })
}

/// Build the application and the registry its connection publishes to.
fn scenario_app(
    started: Arc<Notify>,
    release: Arc<Notify>,
    body_end: BodyEnd,
) -> TestResult<(App, Arc<SessionRegistry<Bytes>>)> {
    let registry = Arc::new(SessionRegistry::<Bytes>::new());
    let app = WireframeApp::new()
        .map(|app| {
            app.with_message_assembler(TestAssembler)
                .with_session_registry(Arc::clone(&registry))
        })
        .and_then(|app| {
            app.streaming_route(LIVE_ROUTE, releasable_handler(started, release, body_end))
        })
        .map_err(|error| TestError::Msg(format!("build the application: {error}")))?;
    Ok((app, registry))
}

/// Return the push handle of the scenario's single connection.
fn only_handle(registry: &SessionRegistry<Bytes>) -> TestResult<PushHandle<Bytes>> {
    registry
        .active_handles()
        .into_iter()
        .next()
        .map(|(_, handle)| handle)
        .ok_or_else(|| TestError::Msg("the connection should be registered".to_owned()))
}

/// The handler finishes and its reply is written before the connection ends.
#[tokio::test(start_paused = true)]
async fn a_graceful_close_lets_a_running_streaming_handler_reply() -> TestResult {
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let body_end = BodyEnd::default();
    let (app, registry) =
        scenario_app(Arc::clone(&started), Arc::clone(&release), body_end.clone())?;
    let Scenario {
        mut client,
        connection,
    } = spawn_connection(app).await?;
    open_body(&mut client, LIVE_ROUTE, LIVE_KEY, &started).await?;
    let handle = only_handle(&registry)?;

    // Recorded synchronously, so the close is known to precede the release
    // of a handler that is still running.
    let request = handle.request_close(CloseMode::graceful(DEADLINE));
    ensure(
        request == Ok(CloseRequest::Accepted),
        format!("the close request should be recorded: {request:?}"),
    )?;
    release.notify_one();

    let reply = read_reply(&mut client, "the live handler's reply").await?;
    ensure(
        reply == b"live",
        "the admitted handler's reply must be written",
    )?;
    ensure(
        body_end.kind() == Some(io::ErrorKind::ConnectionAborted),
        format!(
            "the close must end the admitted body with an abort, got {:?}",
            body_end.kind()
        ),
    )?;
    let end = bounded("the end of the stream", client.next()).await?;
    ensure(end.is_none(), "the connection should end after the reply")?;
    bounded("the connection task", connection).await???;
    Ok(())
}

/// A handler that never returns is abandoned when the deadline passes.
#[tokio::test(start_paused = true)]
async fn a_graceful_close_abandons_a_streaming_handler_at_its_deadline() -> TestResult {
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let (app, registry) = scenario_app(
        Arc::clone(&started),
        Arc::clone(&release),
        BodyEnd::default(),
    )?;
    let Scenario {
        mut client,
        connection,
    } = spawn_connection(app).await?;
    open_body(&mut client, LIVE_ROUTE, LIVE_KEY, &started).await?;
    let handle = only_handle(&registry)?;
    let requested = Instant::now();

    let outcome = handle
        .close(CloseMode::graceful(DEADLINE))
        .await
        .map_err(|error| TestError::Msg(format!("the close was refused: {error}")))?;

    ensure(
        outcome == CloseOutcome::Abandoned,
        format!("an expired close flushes nothing: {outcome:?}"),
    )?;
    ensure(
        requested.elapsed() == DEADLINE,
        "the handler should keep the whole deadline before it is abandoned",
    )?;
    let end = bounded("the end of the stream", client.next()).await?;
    ensure(end.is_none(), "no reply follows an abandoned handler")?;
    bounded("the connection task", connection).await???;
    Ok(())
}

/// A stop that lands together with the close request does not wait.
///
/// Both signals are ready before the loop next runs. The stop must win, as it
/// does at the top of every step: the handler is never released, so a close
/// that waited for it would hold the connection for the whole deadline.
#[tokio::test(start_paused = true)]
async fn a_stop_arriving_with_a_graceful_close_does_not_wait_for_the_handler() -> TestResult {
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let (app, registry) = scenario_app(
        Arc::clone(&started),
        Arc::clone(&release),
        BodyEnd::default(),
    )?;
    let (
        Scenario {
            mut client,
            connection,
        },
        stop,
    ) = spawn_stoppable_connection(app, DUPLEX_CAPACITY).await?;
    open_body(&mut client, LIVE_ROUTE, LIVE_KEY, &started).await?;
    let handle = only_handle(&registry)?;
    let requested = Instant::now();

    stop.cancel();
    let request = handle.request_close(CloseMode::graceful(DEADLINE));
    ensure(
        request == Ok(CloseRequest::Accepted),
        format!("the close request should be recorded: {request:?}"),
    )?;

    bounded("the connection task", connection).await???;
    ensure(
        requested.elapsed() < DEADLINE,
        "a stopped connection must not wait out the close deadline for a handler",
    )?;
    Ok(())
}

/// A stop ends a terminal wait that began before it.
///
/// The handler has observed its body ending and is still running, so the
/// graceful close is inside the terminal wait with the whole deadline ahead.
/// The stop must end that wait at once rather than after the deadline.
#[tokio::test(start_paused = true)]
async fn a_stop_ends_a_hung_terminal_handler_wait() -> TestResult {
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let body_end = BodyEnd::default();
    let (app, registry) =
        scenario_app(Arc::clone(&started), Arc::clone(&release), body_end.clone())?;
    let (
        Scenario {
            mut client,
            connection,
        },
        stop,
    ) = spawn_stoppable_connection(app, DUPLEX_CAPACITY).await?;
    open_body(&mut client, LIVE_ROUTE, LIVE_KEY, &started).await?;
    let handle = only_handle(&registry)?;
    let requested = Instant::now();
    let request = handle.request_close(CloseMode::graceful(DEADLINE));
    ensure(
        request == Ok(CloseRequest::Accepted),
        format!("the close request should be recorded: {request:?}"),
    )?;
    // The terminal exchange has started once the handler has observed the
    // body's ending; only then is there a wait for the stop to interrupt.
    bounded("the terminal body error", body_end.observed.notified()).await?;

    stop.cancel();
    bounded("the connection task", connection).await???;
    ensure(
        requested.elapsed() < DEADLINE,
        "a stop must end the terminal handler wait instead of waiting out the deadline",
    )?;
    Ok(())
}

/// Transport capacity small enough that a push write must block.
const DRAIN_CAPACITY: usize = 256;
/// Push frame larger than the transport capacity, so its write stalls. The
/// default codec accepts frames up to 1024 bytes, which the push template
/// inherits, so the frame is exactly that limit rather than larger.
const BLOCKING_PUSH: usize = 1024;

/// A completed peer-EOF drain does not flush a live exchange.
///
/// The peer half-closes while a push write is stalled; the write observes the
/// half-close and drains what the queues hold. The streaming exchange is still
/// live and is aborted without a reply, so the close must report `Abandoned`
/// rather than `Flushed`. The peer is not read again until the close is
/// recorded, so the stalled write cannot finish before the request.
#[tokio::test(start_paused = true)]
async fn a_drain_during_a_push_write_does_not_flush_a_live_exchange() -> TestResult {
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let (app, registry) = scenario_app(
        Arc::clone(&started),
        Arc::clone(&release),
        BodyEnd::default(),
    )?;
    let Scenario {
        mut client,
        connection,
    } = spawn_connection_buffering(app, DRAIN_CAPACITY).await?;
    open_body(&mut client, LIVE_ROUTE, LIVE_KEY, &started).await?;
    let handle = only_handle(&registry)?;
    handle
        .push_high_priority(Bytes::from(vec![b'p'; BLOCKING_PUSH]))
        .await
        .map_err(|error| TestError::Msg(format!("the push should be accepted: {error:?}")))?;
    // Let the loop enter the push write and stall on the small transport.
    tokio::time::sleep(Duration::from_millis(10)).await;
    // The peer half-closes its write side, which the stalled write observes.
    client
        .get_mut()
        .shutdown()
        .await
        .map_err(|error| TestError::Msg(format!("the peer should half-close: {error}")))?;
    tokio::time::sleep(Duration::from_millis(10)).await;
    // The close is recorded while the stalled write still owes the peer its
    // frame, so the drain cannot have completed yet.
    let close = handle.close(CloseMode::graceful(DEADLINE));
    let (ending, frame) = bounded("the close and the pushed frame", async {
        tokio::join!(close, client.next())
    })
    .await?;
    let payload = frame.ok_or_else(|| TestError::Msg("the connection ended early".into()))??;
    ensure(
        payload.len() == BLOCKING_PUSH,
        "the queued push must be written in full",
    )?;
    let outcome =
        ending.map_err(|error| TestError::Msg(format!("the close was refused: {error}")))?;
    ensure(
        outcome == CloseOutcome::Abandoned,
        format!("an aborted live exchange must report an abandonment: {outcome:?}"),
    )?;
    bounded("the connection task", connection).await???;
    Ok(())
}

/// An immediate close pre-empts a stalled push write before its idle grace.
///
/// The push frame is larger than the transport capacity, so the write blocks.
/// The immediate close must pre-empt the connection loop and abandon the write
/// without waiting for the write's own idle grace; the close reports
/// `Abandoned` because the frame never completed.
#[tokio::test(start_paused = true)]
async fn an_immediate_close_pre_empts_a_stalled_push_write() -> TestResult {
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let (app, registry) = scenario_app(
        Arc::clone(&started),
        Arc::clone(&release),
        BodyEnd::default(),
    )?;
    let Scenario {
        client: _client,
        connection,
    } = spawn_connection_buffering(app, DRAIN_CAPACITY).await?;
    // Let the connection task register its handle before the push is queued.
    tokio::time::sleep(Duration::from_millis(1)).await;
    let handle = only_handle(&registry)?;
    handle
        .push_high_priority(Bytes::from(vec![b'p'; BLOCKING_PUSH]))
        .await
        .map_err(|error| TestError::Msg(format!("the push should be accepted: {error:?}")))?;
    // Let the loop enter the push write and stall on the small transport.
    tokio::time::sleep(Duration::from_millis(10)).await;
    let closed_at = Instant::now();
    let outcome = handle
        .close(CloseMode::Immediate)
        .await
        .map_err(|error| TestError::Msg(format!("the close was refused: {error}")))?;
    let waited = closed_at.elapsed();

    ensure(
        outcome == CloseOutcome::Abandoned,
        format!("a stalled write must abandon the close: {outcome:?}"),
    )?;
    ensure(
        waited < PEER_CLOSED_RESPONSE_GRACE,
        format!("the close must pre-empt the write before its idle grace; waited {waited:?}"),
    )?;
    bounded("the connection task", connection).await???;
    Ok(())
}
