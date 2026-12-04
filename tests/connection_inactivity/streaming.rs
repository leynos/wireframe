//! Replies to streaming requests, and what they do to the deadline.
//!
//! A streaming handler may answer before its request body has finished
//! arriving. That reply is not activity: the peer has completed nothing. These
//! tests drive real connections to show the reply is attributed to its own
//! request, neither borrowing another message's completion nor costing a later
//! reply its own.

use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use tokio::{io::AsyncWriteExt, time::sleep};
use wireframe::{
    app::{Envelope, Handler, StreamingHandler},
    inactivity::InactivityConfig,
    message_assembler::MessageKey,
    request::{RequestBodyStream, RequestParts},
    serializer::{BincodeSerializer, Serializer},
    test_helpers::{TestAssembler, first_frame_payload},
};
use wireframe_testing::TestResult;

use crate::{
    fallible_check::check,
    fallible_check_equal::check_equal,
    inactivity_support::{Connection, InactivityApp, PERIOD, ROUTE, wire_frame},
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
