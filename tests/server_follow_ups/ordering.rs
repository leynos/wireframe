//! Yield-independent ordering of a reply and its follow-ups.
//!
//! Each handler queues a push and builds its composition, then either returns
//! at once or suspends once before returning. The push may land on either side
//! of the reply, because ordinary own-connection push order is unspecified;
//! the reply and its follow-ups must keep the same order and identifiers in
//! both cases. A second comparison repeats this with a streamed reply, whose
//! terminator must precede the follow-ups.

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
    CONCURRENT_PUSH,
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

/// Queue one push through the handle connection setup made reachable.
async fn queue_push(log: &HookLog) {
    let handle = log
        .push_handle()
        .expect("connection setup must capture the push handle");
    handle
        .push_high_priority(Bytes::from_static(CONCURRENT_PUSH))
        .await
        .expect("the push must be accepted");
}

/// Handler that queues a push and builds `response` before optionally
/// suspending once.
fn queued_handler(
    recorder: &Arc<HookLog>,
    yields: bool,
    build: fn() -> Response<Envelope, ()>,
) -> ResponseHandler<Envelope> {
    let shared = Arc::clone(recorder);
    Arc::new(move |_request: &Envelope, _| {
        let handler_log = Arc::clone(&shared);
        Box::pin(async move {
            let response = build();
            queue_push(&handler_log).await;
            if yields {
                PendingOnce::default().await;
            }
            response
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

/// Run `handler` on a real server connection and read `count` raw frames.
///
/// `log` must be the same recorder the handler captured, because connection
/// setup stores the push handle there.
async fn collect_wire(
    log: &Arc<HookLog>,
    handler: ResponseHandler<Envelope>,
    count: usize,
    terminator: Option<Bytes>,
) -> TestResult<Vec<Bytes>> {
    let (ended_tx, ended_rx) = oneshot::channel();
    let app = build_app(log, terminator, ended_tx, handler)?;
    let server = start_server(app).await?;
    let mut client = TcpStream::connect(server.addr).await?;
    client.write_all(&build_request(ROUTE)?).await?;
    let mut frames = Framed::new(client, client_codec().decoder());

    let mut wire = Vec::with_capacity(count);
    for _ in 0..count {
        wire.push(next_frame(&mut frames).await?);
    }

    drop(frames);
    await_connection_end(ended_rx).await?;
    server.stop().await?;
    Ok(wire)
}

/// Remove the single push frame from `wire`, failing on any other count.
///
/// The push is allowed anywhere because its order relative to the reply is
/// unspecified; what matters is that it arrives once and never inside a frame.
fn strip_pushes(wire: &[Bytes]) -> TestResult<Vec<Bytes>> {
    let mut remaining = Vec::with_capacity(wire.len());
    let mut pushes = 0;
    for frame in wire {
        if marked_body(frame)? == CONCURRENT_PUSH {
            pushes += 1;
        } else {
            remaining.push(frame.clone());
        }
    }
    if pushes != 1 {
        return Err(TestError::Msg(format!(
            "expected exactly one push frame, got {pushes}"
        )));
    }
    Ok(remaining)
}

/// Collect the single-reply wire for a handler that may yield after queuing.
async fn collect_composed(yields: bool) -> TestResult<Vec<Envelope>> {
    let log = Arc::new(HookLog::default());
    let handler = queued_handler(&log, yields, composed_response);
    let wire = collect_wire(&log, handler, 4, None).await?;
    let frames = strip_pushes(&wire)?;
    let decoded = frames
        .iter()
        .map(decode_envelope)
        .collect::<TestResult<Vec<Envelope>>>()?;
    assert_envelope_order(&decoded)?;
    Ok(decoded)
}

/// Collect the streamed wire for a handler that may yield after queuing.
async fn collect_streamed(yields: bool) -> TestResult<Vec<Bytes>> {
    let log = Arc::new(HookLog::default());
    let handler = queued_handler(&log, yields, streamed_response);
    let wire = collect_wire(&log, handler, 6, Some(Bytes::from_static(b"END"))).await?;
    let frames = strip_pushes(&wire)?;
    assert_streamed_order(&frames)?;
    Ok(frames)
}

/// Require `collect` to produce the same wire whether or not its handler
/// yields after queuing.
async fn assert_yield_independent<T, C, Fut>(label: &str, collect: C) -> TestResult
where
    T: PartialEq + std::fmt::Debug,
    C: Fn(bool) -> Fut,
    Fut: Future<Output = TestResult<T>>,
{
    let immediate = collect(false).await?;
    let deferred = collect(true).await?;

    if immediate == deferred {
        return Ok(());
    }
    Err(TestError::Msg(format!(
        "the yielding handler changed the {label} order\nimmediate: {immediate:?}\ndeferred: \
         {deferred:?}"
    )))
}

/// A handler that yields after queuing must produce the same reply and
/// follow-up order as one that returns at once.
#[tokio::test]
async fn yielding_after_queuing_does_not_change_the_reply_order() -> TestResult {
    assert_yield_independent("reply", collect_composed).await
}

/// A streamed reply keeps its data, terminator and follow-up order regardless
/// of where the handler's future yields.
#[tokio::test]
async fn yielding_after_queuing_does_not_change_the_streamed_reply_order() -> TestResult {
    assert_yield_independent("streamed reply", collect_streamed).await
}

/// Reply that streams two frames and then adds two follow-ups.
fn streamed_response() -> Response<Envelope, ()> {
    let stream: FrameStream<Envelope, ()> = Box::pin(futures::stream::iter(vec![
        Ok(Envelope::new(ROUTE, None, vec![1])),
        Ok(Envelope::new(ROUTE, None, vec![2])),
    ]));
    Response::Stream(stream).with_follow_ups([
        Envelope::new(ROUTE, Some(OTHER_CORRELATION), vec![3]),
        Envelope::new(ROUTE, None, vec![4]),
    ])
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

/// The five frames of one streamed follow-up exchange, in wire order.
struct StreamedFrames<'a> {
    /// First streamed data frame.
    first: &'a Bytes,
    /// Second streamed data frame.
    second: &'a Bytes,
    /// Protocol terminator.
    terminator: &'a Bytes,
    /// First follow-up.
    first_follow_up: &'a Bytes,
    /// Second follow-up.
    second_follow_up: &'a Bytes,
}

/// Split `wire` into the five frames the streamed scenario expects.
fn streamed_frames(wire: &[Bytes]) -> Result<StreamedFrames<'_>, TestError> {
    if wire.len() != 5 {
        return Err(TestError::Msg(format!(
            "expected five frames, got {}",
            wire.len()
        )));
    }
    Ok(StreamedFrames {
        first: wire
            .first()
            .ok_or_else(|| TestError::Msg("the first streamed frame is missing".into()))?,
        second: wire
            .get(1)
            .ok_or_else(|| TestError::Msg("the second streamed frame is missing".into()))?,
        terminator: wire
            .get(2)
            .ok_or_else(|| TestError::Msg("the stream terminator is missing".into()))?,
        first_follow_up: wire
            .get(3)
            .ok_or_else(|| TestError::Msg("the first follow-up is missing".into()))?,
        second_follow_up: wire
            .get(4)
            .ok_or_else(|| TestError::Msg("the second follow-up is missing".into()))?,
    })
}

/// Require streamed data, the terminator, and the follow-ups in that order.
fn assert_streamed_order(wire: &[Bytes]) -> TestResult {
    let frames = streamed_frames(wire)?;
    let first = decode_envelope(frames.first)?;
    let second = decode_envelope(frames.second)?;
    let terminator_body = marked_body(frames.terminator)?;
    let first_follow_up = decode_envelope(frames.first_follow_up)?;
    let second_follow_up = decode_envelope(frames.second_follow_up)?;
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
            "the first streamed frame must keep its payload",
            first.payload_bytes() == [1],
        ),
        (
            "the second streamed frame must keep its payload",
            second.payload_bytes() == [2],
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
