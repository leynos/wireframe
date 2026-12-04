//! A graceful close requested while a streaming handler is still running.
//!
//! The handler was admitted before the close, so the close must let it finish
//! and write its reply, while the body it was reading ends with an error
//! because no further frame is read. These tests drive the production
//! connection loop over one in-memory transport with the clock paused, so the
//! close's deadline is reached exactly and never waited for in real time.

use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use futures::StreamExt;
use tokio::{sync::Notify, time::Instant};
use wireframe_testing::{TestError, TestResult};

use super::watch_support::{
    App,
    DUPLEX_CAPACITY,
    Scenario,
    bounded,
    ensure,
    open_body,
    read_reply,
    send_complete,
    spawn_connection,
    spawn_stoppable_connection,
};
use crate::{
    app::{Envelope, ResponseHandler, StreamingHandler, WireframeApp},
    close::{CloseMode, CloseOutcome, CloseRequest},
    correlation::CorrelatableFrame,
    push::PushHandle,
    request::{RequestBodyStream, RequestParts},
    response::Response,
    session::SessionRegistry,
    test_helpers::TestAssembler,
};

/// Route whose streaming handler holds the dispatch slot open.
const LIVE_ROUTE: u32 = 80;
/// Route whose completed messages are parked behind the live body.
const PARKED_ROUTE: u32 = 81;
/// Message key of the live streaming body.
const LIVE_KEY: u64 = 51;
/// Message key of the first parked message.
const FIRST_PARKED_KEY: u64 = 52;
/// Message key of the second parked message.
const SECOND_PARKED_KEY: u64 = 53;
/// Deadline the graceful close is given.
const DEADLINE: Duration = Duration::from_secs(60);

/// Handler that waits to be released, then answers whatever its body did.
fn releasable_handler(started: Arc<Notify>, release: Arc<Notify>) -> StreamingHandler {
    Arc::new(move |_parts: RequestParts, _body: RequestBodyStream, _| {
        let start_signal = Arc::clone(&started);
        let release_signal = Arc::clone(&release);
        Box::pin(async move {
            start_signal.notify_one();
            release_signal.notified().await;
            Some(Bytes::from_static(b"live"))
        })
    })
}

/// Build the application with the live route and its registry.
fn base_scenario_app(
    started: Arc<Notify>,
    release: Arc<Notify>,
) -> TestResult<(App, Arc<SessionRegistry<Bytes>>)> {
    let registry = Arc::new(SessionRegistry::<Bytes>::new());
    let app = WireframeApp::new()
        .map(|app| {
            app.with_message_assembler(TestAssembler)
                .with_session_registry(Arc::clone(&registry))
        })
        .and_then(|app| app.streaming_route(LIVE_ROUTE, releasable_handler(started, release)))
        .map_err(|error| TestError::Msg(format!("build the application: {error}")))?;
    Ok((app, registry))
}

/// Build the application and the registry its connection publishes to.
fn scenario_app(
    started: Arc<Notify>,
    release: Arc<Notify>,
) -> TestResult<(App, Arc<SessionRegistry<Bytes>>)> {
    base_scenario_app(started, release)
}

/// Build the application whose parked route can hold its first reply.
fn parked_scenario_app(
    started: Arc<Notify>,
    release: Arc<Notify>,
    gated: Arc<Notify>,
    gate_release: Arc<Notify>,
) -> TestResult<(App, Arc<SessionRegistry<Bytes>>)> {
    let (base_app, registry) = base_scenario_app(started, release)?;
    let app = base_app
        .route_response(PARKED_ROUTE, gated_parked_handler(gated, gate_release))
        .map_err(|error| TestError::Msg(format!("build the application: {error}")))?;
    Ok((app, registry))
}

/// Handler for the parked route that holds its first reply until released.
fn gated_parked_handler(
    gated: Arc<Notify>,
    gate_release: Arc<Notify>,
) -> ResponseHandler<Envelope> {
    Arc::new(move |request: &Envelope, _| {
        let is_gated = request.payload_bytes() == b"gate";
        let entered = Arc::clone(&gated);
        let release = Arc::clone(&gate_release);
        let correlation = request.correlation_id();
        Box::pin(async move {
            if is_gated {
                entered.notify_one();
                release.notified().await;
            }
            Response::Single(Envelope::new(PARKED_ROUTE, correlation, b"parked".to_vec()))
        })
    })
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
    let (app, registry) = scenario_app(Arc::clone(&started), Arc::clone(&release))?;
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
    let (app, registry) = scenario_app(Arc::clone(&started), Arc::clone(&release))?;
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
    let (app, registry) = scenario_app(Arc::clone(&started), Arc::clone(&release))?;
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

/// A close recorded during the parked drain stops it before the next message.
///
/// The parked gauge proves both messages are queued before the slot frees, and
/// the gated first reply proves the drain is in progress when the close is
/// recorded. Removing the drain's closing guard would dispatch the second
/// message after the close.
#[cfg(feature = "metrics")]
#[tokio::test(start_paused = true)]
async fn a_close_stops_the_parked_drain_between_messages() -> TestResult {
    use metrics_util::debugging::DebuggingRecorder;

    use super::parked_gauge_tests::await_gauge;

    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _recorder = ::metrics::set_default_local_recorder(&recorder);

    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let gated = Arc::new(Notify::new());
    let gate_release = Arc::new(Notify::new());
    let (app, registry) = parked_scenario_app(
        Arc::clone(&started),
        Arc::clone(&release),
        Arc::clone(&gated),
        Arc::clone(&gate_release),
    )?;
    let Scenario {
        mut client,
        connection,
    } = spawn_connection(app).await?;
    open_body(&mut client, LIVE_ROUTE, LIVE_KEY, &started).await?;
    send_complete(&mut client, PARKED_ROUTE, FIRST_PARKED_KEY, b"gate").await?;
    send_complete(&mut client, PARKED_ROUTE, SECOND_PARKED_KEY, b"plain").await?;
    await_gauge(&snapshotter, 2.0).await?;

    // Free the slot. The drain starts with the gated message and holds there,
    // so the second message is still parked when the close is recorded.
    release.notify_one();
    let reply = read_reply(&mut client, "the live handler's reply").await?;
    ensure(
        reply == b"live",
        "the admitted handler's reply must be written",
    )?;
    bounded("the drain reaching its first reply", gated.notified()).await?;

    let handle = only_handle(&registry)?;
    let request = handle.request_close(CloseMode::graceful(DEADLINE));
    ensure(
        request == Ok(CloseRequest::Accepted),
        format!("the close request should be recorded: {request:?}"),
    )?;
    gate_release.notify_one();

    let parked_reply = read_reply(&mut client, "the first parked reply").await?;
    ensure(
        parked_reply == b"parked",
        "the reply already dispatched before the close must be written",
    )?;
    let end = bounded("the end of the stream", client.next()).await?;
    ensure(
        end.is_none(),
        "the second parked message must not be dispatched after the close",
    )?;
    bounded("the connection task", connection).await???;
    Ok(())
}
