//! Yield-independent ordering of a reply and its follow-ups.
//!
//! Two handlers return identical compositions; one suspends once before it
//! returns. Both are driven through a real server connection and their decoded
//! frames must match. A second scenario streams its reply and proves the
//! terminator precedes the follow-ups.

use std::{
    future::Future,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

use bytes::Bytes;
use tokio::{io::AsyncWriteExt, net::TcpStream, sync::oneshot};
use tokio_util::codec::Framed;
use wireframe::{
    app::{Envelope, ResponseHandler},
    codec::FrameCodec,
    correlation::CorrelatableFrame,
    response::{FrameStream, Response},
};
use wireframe_testing::{TestError, TestResult};

use crate::{
    FIRST_FOLLOW_UP,
    OTHER_CORRELATION,
    REPLY_PAYLOAD,
    REQUEST_CORRELATION,
    SECOND_FOLLOW_UP,
    composed_response,
    harness::{
        ROUTE,
        await_connection_end,
        build_app,
        build_request,
        client_codec,
        decode_envelope,
        marked_body,
        next_frame,
        start_server,
    },
    hook_recorder::HookLog,
};

/// Handler that returns the composition without suspending.
fn immediate_handler() -> ResponseHandler<Envelope> {
    Arc::new(|_request: &Envelope| Box::pin(async { composed_response() }))
}

/// Handler that suspends once before returning the same composition.
fn deferred_handler() -> ResponseHandler<Envelope> {
    Arc::new(|_request: &Envelope| {
        Box::pin(async {
            PendingOnce::default().await;
            composed_response()
        })
    })
}

/// Future that wakes itself and stays pending for exactly one poll.
#[derive(Default)]
struct PendingOnce {
    /// Whether the first poll has already happened.
    polled: bool,
}

impl Future for PendingOnce {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.polled {
            return Poll::Ready(());
        }
        self.polled = true;
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

/// Run `handler` on a real server connection and decode `count` frames.
async fn collect_envelopes(
    handler: ResponseHandler<Envelope>,
    count: usize,
) -> TestResult<Vec<Envelope>> {
    let log = Arc::new(HookLog::default());
    let (ended_tx, ended_rx) = oneshot::channel();
    let app = build_app(&log, None, ended_tx, handler)?;
    let server = start_server(app).await?;
    let mut client = TcpStream::connect(server.addr).await?;
    client.write_all(&build_request(ROUTE)?).await?;
    let mut frames = Framed::new(client, client_codec().decoder());

    let mut decoded = Vec::with_capacity(count);
    for _ in 0..count {
        let frame = next_frame(&mut frames).await?;
        decoded.push(decode_envelope(&frame)?);
    }

    drop(frames);
    await_connection_end(ended_rx).await?;
    server.stop().await?;
    Ok(decoded)
}

/// Require the reply and both follow-ups in their declared order.
fn assert_envelope_order(frames: &[Envelope]) -> TestResult {
    if frames.len() != 3 {
        return Err(TestError::Msg(format!(
            "expected exactly three frames, got {}",
            frames.len()
        )));
    }
    let reply = frames
        .first()
        .ok_or_else(|| TestError::Msg("the reply frame is missing".into()))?;
    let first = frames
        .get(1)
        .ok_or_else(|| TestError::Msg("the first follow-up is missing".into()))?;
    let second = frames
        .get(2)
        .ok_or_else(|| TestError::Msg("the second follow-up is missing".into()))?;
    if reply.correlation_id() != Some(REQUEST_CORRELATION)
        || reply.payload_bytes() != [REPLY_PAYLOAD]
    {
        return Err(TestError::Msg(format!(
            "the reply must inherit the request correlation and payload: {reply:?}"
        )));
    }
    if first.correlation_id() != Some(OTHER_CORRELATION)
        || first.payload_bytes() != [FIRST_FOLLOW_UP]
    {
        return Err(TestError::Msg(format!(
            "the first follow-up must keep its own correlation and payload: {first:?}"
        )));
    }
    if second.correlation_id().is_some() || second.payload_bytes() != [SECOND_FOLLOW_UP] {
        return Err(TestError::Msg(format!(
            "the second follow-up must keep its absent correlation and payload: {second:?}"
        )));
    }
    Ok(())
}

/// A handler that yields once before returning must produce the same wire
/// order as one that returns immediately.
#[tokio::test]
async fn yielding_after_queuing_does_not_change_the_wire_order() -> TestResult {
    let immediate = collect_envelopes(immediate_handler(), 3).await?;
    let deferred = collect_envelopes(deferred_handler(), 3).await?;

    assert_envelope_order(&immediate)?;
    if immediate != deferred {
        return Err(TestError::Msg(format!(
            "the yielding handler changed the wire order\nimmediate: {immediate:?}\ndeferred: \
             {deferred:?}"
        )));
    }
    Ok(())
}

/// A streamed reply writes its terminator before its follow-ups.
#[tokio::test]
async fn a_streamed_reply_terminates_before_its_follow_ups() -> TestResult {
    let log = Arc::new(HookLog::default());
    let (ended_tx, ended_rx) = oneshot::channel();
    let app = build_app(
        &log,
        Some(Bytes::from_static(b"END")),
        ended_tx,
        streamed_handler(),
    )?;
    let server = start_server(app).await?;
    let mut client = TcpStream::connect(server.addr).await?;
    client.write_all(&build_request(ROUTE)?).await?;
    let mut frames = Framed::new(client, client_codec().decoder());

    let mut wire = Vec::with_capacity(5);
    for _ in 0..5 {
        wire.push(next_frame(&mut frames).await?);
    }

    drop(frames);
    await_connection_end(ended_rx).await?;
    server.stop().await?;
    assert_streamed_order(&wire)
}

/// Handler that streams two frames and then adds two follow-ups.
fn streamed_handler() -> ResponseHandler<Envelope> {
    Arc::new(|_request: &Envelope| {
        Box::pin(async {
            let stream: FrameStream<Envelope, ()> = Box::pin(futures::stream::iter(vec![
                Ok(Envelope::new(ROUTE, None, vec![1])),
                Ok(Envelope::new(ROUTE, None, vec![2])),
            ]));
            Response::Stream(stream).with_follow_ups(vec![
                Envelope::new(ROUTE, Some(OTHER_CORRELATION), vec![3]),
                Envelope::new(ROUTE, None, vec![4]),
            ])
        })
    })
}

/// Require streamed data, the terminator, and the follow-ups in that order.
fn assert_streamed_order(wire: &[Bytes]) -> TestResult {
    if wire.len() != 5 {
        return Err(TestError::Msg(format!(
            "expected five frames, got {}",
            wire.len()
        )));
    }
    let first_frame = wire
        .first()
        .ok_or_else(|| TestError::Msg("the first streamed frame is missing".into()))?;
    let second_frame = wire
        .get(1)
        .ok_or_else(|| TestError::Msg("the second streamed frame is missing".into()))?;
    let terminator = wire
        .get(2)
        .ok_or_else(|| TestError::Msg("the stream terminator is missing".into()))?;
    let first_follow_up_frame = wire
        .get(3)
        .ok_or_else(|| TestError::Msg("the first follow-up is missing".into()))?;
    let second_follow_up_frame = wire
        .get(4)
        .ok_or_else(|| TestError::Msg("the second follow-up is missing".into()))?;
    let first = decode_envelope(first_frame)?;
    let second = decode_envelope(second_frame)?;
    let terminator_body = marked_body(terminator)?;
    let first_follow_up = decode_envelope(first_follow_up_frame)?;
    let second_follow_up = decode_envelope(second_follow_up_frame)?;
    let checks = [
        (
            "every streamed frame must inherit the request correlation",
            first.correlation_id() == Some(REQUEST_CORRELATION),
        ),
        (
            "every streamed frame must inherit the request correlation",
            second.correlation_id() == Some(REQUEST_CORRELATION),
        ),
        (
            "the stream terminator must follow the data frames",
            terminator_body == b"END",
        ),
        (
            "the first follow-up must follow the terminator with its own id",
            first_follow_up.correlation_id() == Some(OTHER_CORRELATION),
        ),
        (
            "the first follow-up must keep its payload",
            first_follow_up.payload_bytes() == [3],
        ),
        (
            "the second follow-up must follow the terminator with no id",
            second_follow_up.correlation_id().is_none(),
        ),
        (
            "the second follow-up must keep its payload",
            second_follow_up.payload_bytes() == [4],
        ),
    ];
    if let Some((message, _)) = checks.iter().find(|(_, passed)| !*passed) {
        return Err(TestError::Msg((*message).into()));
    }
    Ok(())
}
