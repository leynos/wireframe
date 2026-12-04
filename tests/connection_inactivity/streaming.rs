//! Replies to streaming requests, and what they do to the deadline.
//!
//! A streaming handler may answer before its request body has finished
//! arriving. That reply is not activity: the peer has completed nothing. These
//! tests drive real connections to show the reply is attributed to its own
//! request, neither borrowing another message's completion nor costing a later
//! reply its own.

use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use rstest::rstest;
use tokio::{io::AsyncWriteExt, time::sleep};
use wireframe::{
    app::{Envelope, Handler, StreamingHandler},
    inactivity::{ActivityRule, InactivityConfig, InactivityDecision, InactivityHandle},
    message_assembler::{FrameSequence, MessageKey},
    request::{RequestBodyStream, RequestParts},
    serializer::{BincodeSerializer, Serializer},
    test_helpers::{TestAssembler, continuation_frame_payload, first_frame_payload},
};
use wireframe_testing::TestResult;

use crate::{
    fallible_check::check,
    fallible_check_equal::check_equal,
    inactivity_support::{
        Captured,
        Connection,
        InactivityApp,
        PERIOD,
        ROUTE,
        ScriptedProtocol,
        wire_frame,
    },
};

/// Route served by the streaming handler.
const STREAMING_ROUTE: u32 = 2;

/// Route no handler is registered for.
const UNREGISTERED_ROUTE: u32 = 99;

/// Virtual time at which a whole message is sent.
const WHOLE_MESSAGE_AT: Duration = Duration::from_secs(10);

/// How long the delayed handler waits before it answers its unfinished body.
const HANDLER_DELAY: Duration = Duration::from_secs(20);

/// Handler that accepts a request and replies with nothing.
fn silent_handler() -> Handler<Envelope> { Arc::new(|_env: &Envelope| Box::pin(async {})) }

/// Streaming handler that answers after `delay` without reading its body.
///
/// The test never completes the body, so the reply always answers a request
/// that is still arriving.
fn early_replier(delay: Duration) -> StreamingHandler {
    Arc::new(move |_parts: RequestParts, _body: RequestBodyStream| {
        Box::pin(async move {
            sleep(delay).await;
            Some(Bytes::from_static(b"early"))
        })
    })
}

/// Build an application with a streaming route, a buffered route, and a
/// deadline under the default rule.
fn app(streaming: StreamingHandler) -> TestResult<InactivityApp> {
    Ok(InactivityApp::new()?
        .inactivity(InactivityConfig::new(PERIOD))
        .with_message_assembler(TestAssembler)
        .streaming_route(STREAMING_ROUTE, streaming)?
        .route(ROUTE, silent_handler())?)
}

/// Encode one frame of the test assembly protocol for `route`.
///
/// `is_last` says whether the frame completes its message.
fn assembly_frame(route: u32, key: u64, is_last: bool) -> TestResult<Vec<u8>> {
    let payload = first_frame_payload(MessageKey(key), b"body", is_last, None)?;
    let envelope = Envelope::new(route, Some(7), payload);
    wire_frame(&BincodeSerializer.serialize(&envelope)?)
}

#[tokio::test(start_paused = true)]
async fn an_early_streaming_reply_cannot_borrow_an_unhandled_messages_completion() -> TestResult {
    let mut connection = Connection::start(app(early_replier(Duration::ZERO))?).await?;

    // A whole message for a route with no handler completes, and produces no
    // reply cycle of its own.
    sleep(WHOLE_MESSAGE_AT).await;
    let whole = assembly_frame(UNREGISTERED_ROUTE, 1, true)?;
    connection.client.write_all(&whole).await?;
    // A streaming request starts and is answered while its body is unfinished.
    sleep(HANDLER_DELAY).await;
    let unfinished = assembly_frame(STREAMING_ROUTE, 2, false)?;
    connection.client.write_all(&unfinished).await?;
    let (received, closed_at) = connection.read_until_closed().await?;

    check(!received.is_empty(), "the early reply reaches the peer")?;
    // Only the whole message was activity, so the period runs from it.
    check_equal(&closed_at, &(WHOLE_MESSAGE_AT + PERIOD), "closed at")?;
    check_equal(&connection.finish().await?, &1, "teardown count")?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_request_parked_behind_an_early_reply_still_restarts_the_period() -> TestResult {
    let started_at = Duration::from_secs(5);
    let parked_after = Duration::from_secs(5);
    let mut connection = Connection::start(app(early_replier(HANDLER_DELAY))?).await?;

    // The streaming request takes the dispatch slot and is never finished.
    sleep(started_at).await;
    let unfinished = assembly_frame(STREAMING_ROUTE, 1, false)?;
    connection.client.write_all(&unfinished).await?;
    // A whole request arrives while the slot is busy, so it is parked.
    sleep(parked_after).await;
    let whole = assembly_frame(ROUTE, 2, true)?;
    connection.client.write_all(&whole).await?;
    let (_received, closed_at) = connection.read_until_closed().await?;

    // The early reply ends at `started_at + HANDLER_DELAY` and is not
    // activity. The parked request is dispatched then, and the end of its own
    // reply cycle is: the period restarts from that instant, not from when the
    // request arrived.
    check_equal(
        &closed_at,
        &(started_at + HANDLER_DELAY + PERIOD),
        "closed at",
    )?;
    check_equal(&connection.finish().await?, &1, "teardown count")?;
    Ok(())
}

/// Streaming handler that holds its body without reading it or answering.
///
/// Its body channel fills, so a later chunk cannot be admitted and the body
/// stalls until the connection gives up on it.
fn stalled_handler() -> StreamingHandler {
    Arc::new(|_parts: RequestParts, body: RequestBodyStream| {
        Box::pin(async move {
            let _unread = body;
            std::future::pending::<()>().await;
            None
        })
    })
}

/// Encode a non-final continuation frame for the streaming route.
fn continuation_frame(key: u64, sequence: u32) -> TestResult<Vec<u8>> {
    let payload = continuation_frame_payload(
        MessageKey(key),
        FrameSequence::from(sequence),
        b"more",
        false,
    )?;
    let envelope = Envelope::new(STREAMING_ROUTE, Some(7), payload);
    wire_frame(&BincodeSerializer.serialize(&envelope)?)
}

/// A whole request arrives while the connection is failing a stalled body.
///
/// The body stalls once its channel is full, and failing it waits on a handler
/// that never answers. That wait starts before the deadline and ends after it,
/// so the step that began it holds a clock reading the deadline has since
/// passed. The request buffered during the wait is judged by when it arrived:
/// sent before the deadline it re-arms the deadline when it is dispatched, and
/// sent after it the expiry is delivered first.
#[rstest]
#[case::sent_before_the_deadline_it_restarts_the_period(Duration::from_secs(50), true)]
#[case::sent_after_the_deadline_the_expiry_is_delivered(Duration::from_secs(65), false)]
#[tokio::test(start_paused = true)]
async fn a_request_buffered_while_a_stalled_body_is_failed_is_judged_by_its_arrival(
    #[case] request_at: Duration,
    #[case] restarts_the_period: bool,
) -> TestResult {
    // Chunks the body channel holds before the next one stalls.
    const CHANNEL_CAPACITY: u32 = 16;
    // The wait for a failed body's handler is the read timeout, set long
    // enough here for that wait to span the deadline.
    let app = app(stalled_handler())?.read_timeout_ms(40_000);
    let mut connection = Connection::start(app).await?;

    // The first frame and fifteen continuations fill the channel; the
    // sixteenth continuation cannot be admitted, and nothing else is sent, so
    // the connection buffers no frame of this body.
    connection
        .client
        .write_all(&assembly_frame(STREAMING_ROUTE, 1, false)?)
        .await?;
    for sequence in 1..=CHANNEL_CAPACITY {
        connection
            .client
            .write_all(&continuation_frame(1, sequence)?)
            .await?;
    }
    sleep(request_at).await;
    connection
        .client
        .write_all(&assembly_frame(ROUTE, 2, true)?)
        .await?;
    let (_received, closed_at) = connection.read_until_closed().await?;

    // The stalled body is failed thirty seconds after it stalls, and its
    // handler is waited on for forty more, so the step ends after the deadline
    // and well before a restarted period would.
    check_equal(
        &(closed_at >= PERIOD * 2),
        &restarts_the_period,
        "whether the buffered request restarted the period",
    )?;
    check(closed_at > PERIOD, "the body's failure spans the deadline")?;
    check_equal(&connection.finish().await?, &1, "teardown count")?;
    Ok(())
}

/// Route whose handler re-arms the connection's deadline when it runs.
const TOUCHING_ROUTE: u32 = 3;

/// Handler that keeps the connection busy for `busy` before returning.
fn slow_handler(busy: Duration) -> Handler<Envelope> {
    Arc::new(move |_env: &Envelope| Box::pin(sleep(busy)))
}

/// Handler that re-arms the deadline it was given, as an application would.
fn touching_handler(deadline: Captured<InactivityHandle>) -> Handler<Envelope> {
    Arc::new(move |_env: &Envelope| {
        let captured = deadline.clone();
        Box::pin(async move {
            if let Ok(handle) = captured.get() {
                handle.touch();
            }
        })
    })
}

/// A request arrives while a parked request's handler runs across the deadline.
///
/// Only the application re-arms this deadline, and the request that arrives
/// would do so if it were dispatched. It is buffered while the parked handler
/// runs. Sent before the deadline it is dispatched and re-arms the deadline;
/// sent after it, the expiry is delivered first and the request never runs.
#[rstest]
#[case::sent_before_the_deadline_it_is_dispatched(Duration::from_secs(45), true)]
#[case::sent_after_the_deadline_the_expiry_comes_first(Duration::from_secs(65), false)]
#[tokio::test(start_paused = true)]
async fn a_request_buffered_while_a_parked_handler_runs_is_judged_by_its_arrival(
    #[case] touching_request_after: Duration,
    #[case] is_dispatched: bool,
) -> TestResult {
    let parked_for = Duration::from_secs(50);
    let deadline = Captured::<InactivityHandle>::default();
    let captured = deadline.clone();
    let protocol = ScriptedProtocol::new(&[InactivityDecision::Close], None)
        .with_setup(move |_pushes, ctx| captured.set(ctx.inactivity().cloned()));
    let log = protocol.log();
    let app = InactivityApp::new()?
        .inactivity(InactivityConfig::new(PERIOD).rearm_on(ActivityRule::Manual))
        .with_message_assembler(TestAssembler)
        .streaming_route(STREAMING_ROUTE, early_replier(HANDLER_DELAY))?
        .route(ROUTE, slow_handler(parked_for))?
        .route(TOUCHING_ROUTE, touching_handler(deadline))?
        .with_protocol(protocol);
    let mut connection = Connection::start(app).await?;

    // An unfinished streaming request takes the slot, and a whole request is
    // parked behind it.
    connection
        .client
        .write_all(&assembly_frame(STREAMING_ROUTE, 1, false)?)
        .await?;
    connection
        .client
        .write_all(&assembly_frame(ROUTE, 2, true)?)
        .await?;
    // The streaming handler answers after `HANDLER_DELAY`; the parked request
    // then runs for `parked_for`, across the deadline at `PERIOD`.
    let drained_at = HANDLER_DELAY + parked_for;
    sleep(touching_request_after).await;
    connection
        .client
        .write_all(&assembly_frame(TOUCHING_ROUTE, 3, true)?)
        .await?;
    let (_received, closed_at) = connection.read_until_closed().await?;

    let expected = if is_dispatched {
        drained_at + PERIOD
    } else {
        drained_at
    };
    check_equal(&closed_at, &expected, "closed at")?;
    check_equal(&log.expiries().len(), &1, "expiries the protocol observed")?;
    check_equal(&connection.finish().await?, &1, "teardown count")?;
    Ok(())
}
