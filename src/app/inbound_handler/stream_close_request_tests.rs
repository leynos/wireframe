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
    spawn_connection,
    spawn_stoppable_connection,
};
use crate::{
    app::{StreamingHandler, WireframeApp},
    close::{CloseMode, CloseOutcome, CloseRequest},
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

/// Handler that waits to be released, then answers whatever its body did.
fn releasable_handler(started: Arc<Notify>, release: Arc<Notify>) -> StreamingHandler {
    Arc::new(move |_parts: RequestParts, _body: RequestBodyStream| {
        let start_signal = Arc::clone(&started);
        let release_signal = Arc::clone(&release);
        Box::pin(async move {
            start_signal.notify_one();
            release_signal.notified().await;
            Some(Bytes::from_static(b"live"))
        })
    })
}

/// Build the application and the registry its connection publishes to.
fn scenario_app(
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

    let closing = tokio::spawn(async move { handle.close(CloseMode::graceful(DEADLINE)).await });
    // Let the loop observe the request while the handler is still held.
    tokio::task::yield_now().await;
    release.notify_one();

    let reply = read_reply(&mut client, "the live handler's reply").await?;
    ensure(
        reply == b"live",
        "the admitted handler's reply must be written",
    )?;
    let end = bounded("the end of the stream", client.next()).await?;
    ensure(end.is_none(), "the connection should end after the reply")?;
    let outcome = bounded("the close", closing).await??;
    ensure(
        outcome == Ok(CloseOutcome::Flushed),
        format!("the close should report a flush: {outcome:?}"),
    )?;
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
