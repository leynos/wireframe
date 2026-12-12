//! Another task closes a connection it holds a handle or an identifier for.

use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use rstest::rstest;
use tokio::{
    net::TcpStream,
    sync::Notify,
    time::{Instant, timeout},
};
use wireframe::{
    close::{CloseMode, CloseOutcome, CloseRequest},
    push::PushError,
};
use wireframe_testing::TestResult;

use super::{
    STALLED_ROUTE,
    stalled_handler,
    support::{
        CloseFixture,
        DRAIN_DEADLINE,
        EVENT_TIMEOUT,
        expect_end_of_stream,
        expect_frame,
        only_connection,
        send_request,
        spawn_server,
        stop,
    },
};

/// Upper bound within which an immediate close must complete.
const IMMEDIATE_BOUND: Duration = Duration::from_secs(2);

/// How a task that is not the connection's own names the connection.
#[derive(Clone, Copy, Debug)]
enum Addressing {
    /// Through the registry, holding only the connection identifier.
    ConnectionId,
    /// Through the push handle recorded at connection setup.
    PushHandle,
}

/// Another task pushes one frame and requests a graceful close.
///
/// The peer reads that frame and then the end of the stream, the caller is
/// told the frame was flushed, and teardown runs exactly once.
#[rstest]
#[case::by_connection_id(Addressing::ConnectionId)]
#[case::by_push_handle(Addressing::PushHandle)]
#[tokio::test]
async fn another_task_pushes_a_frame_and_closes_gracefully(
    #[case] addressing: Addressing,
) -> TestResult {
    let (fixture, app) = CloseFixture::new()?;
    let (addr, shutdown) = spawn_server(app).await?;
    let mut client = TcpStream::connect(addr).await?;
    let (connection_id, handle) = only_connection(&fixture.protocol).await?;
    let mode = CloseMode::graceful(DRAIN_DEADLINE);

    let outcome = match addressing {
        Addressing::ConnectionId => {
            let target = fixture
                .registry
                .get(&connection_id)
                .ok_or("the connection should be registered")?;
            target
                .push_high_priority(Bytes::from_static(b"kicked"))
                .await
                .map_err(|error| format!("the push should be accepted: {error:?}"))?;
            drop(target);
            timeout(EVENT_TIMEOUT, fixture.registry.close(&connection_id, mode)).await
        }
        Addressing::PushHandle => {
            handle
                .push_high_priority(Bytes::from_static(b"kicked"))
                .await
                .map_err(|error| format!("the push should be accepted: {error:?}"))?;
            timeout(EVENT_TIMEOUT, handle.close(mode)).await
        }
    }
    .map_err(|_| "a graceful close of a reading peer should finish promptly")?;

    if outcome != Ok(CloseOutcome::Flushed) {
        return Err(format!("the close should report a flush: {outcome:?}").into());
    }
    expect_frame(&mut client, b"kicked").await?;
    expect_end_of_stream(&mut client).await?;
    stop(&shutdown).await?;
    fixture.expect_teardowns(1).await?;
    if fixture.registry.get(&connection_id).is_some() {
        return Err("a closed connection should leave the registry".into());
    }
    Ok(())
}

/// An immediate close completes within a bound while the handler is stalled.
#[tokio::test]
async fn an_immediate_close_is_bounded_while_a_handler_is_stalled() -> TestResult {
    let (fixture, app) = CloseFixture::new()?;
    let entered = Arc::new(Notify::new());
    let (addr, shutdown) =
        spawn_server(app.route_response(STALLED_ROUTE, stalled_handler(Arc::clone(&entered)))?)
            .await?;
    let mut client = TcpStream::connect(addr).await?;
    let (connection_id, _) = only_connection(&fixture.protocol).await?;
    send_request(&mut client, STALLED_ROUTE, b"").await?;
    timeout(EVENT_TIMEOUT, entered.notified())
        .await
        .map_err(|_| "the stalled handler never started")?;

    let started = Instant::now();
    let outcome = timeout(
        IMMEDIATE_BOUND,
        fixture.registry.close(&connection_id, CloseMode::Immediate),
    )
    .await
    .map_err(|_| "an immediate close must not wait for a stalled handler")?;

    if outcome != Ok(CloseOutcome::Abandoned) {
        return Err(format!("an immediate close flushes nothing: {outcome:?}").into());
    }
    if started.elapsed() >= IMMEDIATE_BOUND {
        return Err("the immediate close exceeded its bound".into());
    }
    expect_end_of_stream(&mut client).await?;
    stop(&shutdown).await?;
    fixture.expect_teardowns(1).await
}

/// A graceful close waits for a stalled handler only until its deadline.
#[tokio::test]
async fn a_graceful_close_abandons_a_stalled_handler_at_its_deadline() -> TestResult {
    const DEADLINE: Duration = Duration::from_millis(200);
    let (fixture, app) = CloseFixture::new()?;
    let entered = Arc::new(Notify::new());
    let (addr, shutdown) =
        spawn_server(app.route_response(STALLED_ROUTE, stalled_handler(Arc::clone(&entered)))?)
            .await?;
    let mut client = TcpStream::connect(addr).await?;
    let (_, handle) = only_connection(&fixture.protocol).await?;
    send_request(&mut client, STALLED_ROUTE, b"").await?;
    timeout(EVENT_TIMEOUT, entered.notified())
        .await
        .map_err(|_| "the stalled handler never started")?;

    let started = Instant::now();
    let outcome = timeout(EVENT_TIMEOUT, handle.close(CloseMode::graceful(DEADLINE)))
        .await
        .map_err(|_| "a graceful close must not outlive its deadline")?;

    if outcome != Ok(CloseOutcome::Abandoned) {
        return Err(format!("an expired close flushes nothing: {outcome:?}").into());
    }
    if started.elapsed() < DEADLINE {
        return Err("the handler should keep the whole deadline".into());
    }
    expect_end_of_stream(&mut client).await?;
    stop(&shutdown).await?;
    fixture.expect_teardowns(1).await
}

/// Closing an already-closed connection is a reported no-op.
#[rstest]
#[case::graceful(CloseMode::graceful(DRAIN_DEADLINE))]
#[case::immediate(CloseMode::Immediate)]
#[tokio::test]
async fn closing_a_closed_connection_is_a_reported_no_op(#[case] mode: CloseMode) -> TestResult {
    let (fixture, app) = CloseFixture::new()?;
    let (addr, shutdown) = spawn_server(app).await?;
    let mut client = TcpStream::connect(addr).await?;
    let (connection_id, handle) = only_connection(&fixture.protocol).await?;
    let first = timeout(EVENT_TIMEOUT, handle.close(CloseMode::Immediate))
        .await
        .map_err(|_| "the first close should finish")?;
    if first != Ok(CloseOutcome::Abandoned) {
        return Err(format!("the first close should end the connection: {first:?}").into());
    }
    expect_end_of_stream(&mut client).await?;

    let by_handle = handle.request_close(mode);
    let waited = timeout(EVENT_TIMEOUT, handle.close(mode))
        .await
        .map_err(|_| "closing a closed connection must not wait")?;
    let by_id = fixture.registry.request_close(&connection_id, mode);
    let waited_by_id = timeout(EVENT_TIMEOUT, fixture.registry.close(&connection_id, mode))
        .await
        .map_err(|_| "closing a closed connection by identifier must not wait")?;

    if by_handle != Ok(CloseRequest::AlreadyClosed) || by_id != Ok(CloseRequest::AlreadyClosed) {
        return Err(format!("requests should report the no-op: {by_handle:?}, {by_id:?}").into());
    }
    if waited != Ok(CloseOutcome::AlreadyClosed) || waited_by_id != Ok(CloseOutcome::AlreadyClosed)
    {
        return Err(format!("waits should report the no-op: {waited:?}, {waited_by_id:?}").into());
    }
    stop(&shutdown).await?;
    fixture.expect_teardowns(1).await
}

/// A push offered once a graceful close has finished is refused.
#[tokio::test]
async fn a_push_after_a_graceful_close_is_refused() -> TestResult {
    let (fixture, app) = CloseFixture::new()?;
    let (addr, shutdown) = spawn_server(app).await?;
    let mut client = TcpStream::connect(addr).await?;
    let (_, handle) = only_connection(&fixture.protocol).await?;

    let outcome = timeout(
        EVENT_TIMEOUT,
        handle.close(CloseMode::graceful(DRAIN_DEADLINE)),
    )
    .await
    .map_err(|_| "an idle connection should close promptly")?;
    if outcome != Ok(CloseOutcome::Flushed) {
        return Err(format!("an idle connection has nothing left to flush: {outcome:?}").into());
    }
    expect_end_of_stream(&mut client).await?;

    match handle.push_high_priority(Bytes::from_static(b"late")).await {
        Err(PushError::Closed) => stop(&shutdown).await,
        other => Err(format!("a closed connection should refuse pushes: {other:?}").into()),
    }
}
