//! A concurrent push interleaves with a reply only at a frame boundary.
//!
//! The transport accepts the reply prefix, signals the test, and holds every
//! later write until released. While it is held, another task queues a push
//! through the handle captured at connection setup. The released connection
//! must deliver the reply, then its follow-ups, then the push, with every
//! frame intact and every correlation identifier preserved.

use std::{io, sync::Arc};

use bytes::Bytes;
use futures::StreamExt;
use tokio::{
    io::{AsyncWriteExt, DuplexStream, duplex},
    sync::oneshot,
    time::timeout,
};
use tokio_util::codec::Framed;
use wireframe::{
    app::{Envelope, ResponseHandler, WireframeApp},
    codec::{FrameCodec, LengthDelimitedDecoder},
    correlation::CorrelatableFrame,
    test_helpers::{JoinOutcome, ServerTaskGuard},
};
use wireframe_testing::{TestError, TestResult};

use super::gated_support::{GatedWriter, HandleCapture, ReleaseGate, expected_reply_frame_len};
use crate::{
    CONCURRENT_PUSH,
    FIRST_FOLLOW_UP,
    GATED_BUFFER,
    OTHER_CORRELATION,
    REPLY_PAYLOAD,
    REQUEST_CORRELATION,
    SECOND_FOLLOW_UP,
    composed_response,
    harness::{
        ROUTE,
        STEP_TIMEOUT,
        build_request,
        client_codec,
        decode_unmarked_envelope,
        next_frame,
    },
};

/// A push from another task reaches the wire only at a frame boundary.
#[tokio::test]
async fn a_concurrent_push_interleaves_only_at_a_frame_boundary() -> TestResult {
    run_immediate_gated_case(composed_response).await
}

/// Run the immediate-reply gated case for `response_factory`.
async fn run_immediate_gated_case(
    response_factory: fn() -> wireframe::response::Response<Envelope, ()>,
) -> TestResult {
    let capture = HandleCapture::default();
    let handler = response_handler(response_factory);
    let (gate, reached) = ReleaseGate::new();
    let gate_threshold = expected_reply_frame_len()?.div_euclid(2).max(1);
    let (mut client, connection) =
        connect_gated(handler, &capture, gate_threshold, Arc::clone(&gate)).await?;
    let ((wire, end), outcome) = connection
        .run_and_join_within(STEP_TIMEOUT, async move {
            client.write_all(&build_request(ROUTE)?).await?;
            let frames = Framed::new(client, client_codec().decoder());
            await_prefix(reached).await?;
            queue_concurrent_push(&capture).await?;
            gate.release();
            collect_immediate_wire(frames).await
        })
        .await?;
    match outcome {
        JoinOutcome::Finished(result) => result?,
        JoinOutcome::Failed(_) => {
            return Err(TestError::Msg("the connection task panicked".into()));
        }
        JoinOutcome::TimedOut => {
            return Err(TestError::Msg("the connection task did not finish".into()));
        }
    }
    assert_gated_frames(
        &[
            &wire.reply,
            &wire.first_follow_up,
            &wire.second_follow_up,
            &wire.push,
        ],
        end.is_none(),
    )
}

/// The four frames of one immediate-reply gated exchange.
struct ImmediateWire {
    /// The reply frame.
    reply: Bytes,
    /// The first follow-up.
    first_follow_up: Bytes,
    /// The second follow-up.
    second_follow_up: Bytes,
    /// The concurrent push.
    push: Bytes,
}

/// Read the reply, follow-ups, and push, then wait for the peer to close.
async fn collect_immediate_wire(
    mut frames: Framed<DuplexStream, LengthDelimitedDecoder>,
) -> TestResult<(ImmediateWire, Option<Bytes>)> {
    let reply = next_frame(&mut frames).await?;
    let first_follow_up = next_frame(&mut frames).await?;
    let second_follow_up = next_frame(&mut frames).await?;
    frames.get_mut().shutdown().await?;
    let push = next_frame(&mut frames).await?;
    let end = await_connection_close(&mut frames).await?;
    Ok((
        ImmediateWire {
            reply,
            first_follow_up,
            second_follow_up,
            push,
        },
        end,
    ))
}

/// Wrap a response factory in the handler signature routes accept.
fn response_handler(
    response_factory: fn() -> wireframe::response::Response<Envelope, ()>,
) -> ResponseHandler<Envelope> {
    Arc::new(move |_request: &Envelope, _| {
        let build = response_factory;
        Box::pin(async move { build() })
    })
}

/// Build the prepared app, spawn it behind a gated writer, and send a request.
async fn connect_gated(
    handler: ResponseHandler<Envelope>,
    capture: &HandleCapture,
    gate_threshold: usize,
    gate: Arc<ReleaseGate>,
) -> TestResult<(DuplexStream, ServerTaskGuard<io::Result<()>>)> {
    let app: WireframeApp = WireframeApp::default()
        .route_response(ROUTE, handler)
        .map_err(|error| TestError::Msg(format!("register the route: {error}")))?
        .with_protocol(capture.clone());
    let prepared_app = app
        .prepare()
        .await
        .map_err(|error| -> Box<dyn std::error::Error + Send + Sync> { Box::new(error) })?;
    let prepared_template = Arc::new(prepared_app);
    let (client, server) = duplex(GATED_BUFFER);
    let writer = GatedWriter::new(server, gate_threshold, gate);
    let connection = ServerTaskGuard::new(tokio::spawn(async move {
        prepared_template.handle_connection_result(writer).await
    }));
    Ok((client, connection))
}

/// Wait until the transport accepted the gated prefix.
async fn await_prefix(reached: oneshot::Receiver<()>) -> TestResult {
    timeout(STEP_TIMEOUT, reached)
        .await
        .map_err(|_| TestError::Msg("the reply prefix never reached the transport".into()))?
        .map_err(|_| TestError::Msg("the prefix signal was dropped".into()))?;
    Ok(())
}

/// Queue the concurrent push from a separate task.
async fn queue_concurrent_push(capture: &HandleCapture) -> TestResult {
    let handle = capture.handle()?;
    tokio::spawn(async move {
        handle
            .push_high_priority(Bytes::from_static(CONCURRENT_PUSH))
            .await
    })
    .await
    .map_err(|_| TestError::Msg("the push task panicked".into()))?
    .map_err(|error| TestError::Msg(format!("the push was rejected: {error:?}")))?;
    Ok(())
}

/// Wait for the peer to close after the final frame.
async fn await_connection_close(
    frames: &mut Framed<DuplexStream, LengthDelimitedDecoder>,
) -> TestResult<Option<Bytes>> {
    timeout(STEP_TIMEOUT, frames.next())
        .await
        .map_err(|_| TestError::Msg("the connection did not close".into()))?
        .transpose()
        .map_err(TestError::from)
}

/// Require intact frames, the declared order, and exactly one push.
fn assert_gated_frames(frames: &[&Bytes], closed: bool) -> TestResult {
    let reply = frames
        .first()
        .copied()
        .ok_or_else(|| TestError::Msg("the reply frame is missing".into()))?;
    let first_follow_up = frames
        .get(1)
        .copied()
        .ok_or_else(|| TestError::Msg("the first follow-up is missing".into()))?;
    let second_follow_up = frames
        .get(2)
        .copied()
        .ok_or_else(|| TestError::Msg("the second follow-up is missing".into()))?;
    let push = frames
        .get(3)
        .copied()
        .ok_or_else(|| TestError::Msg("the concurrent push is missing".into()))?;
    let decoded_reply = decode_unmarked_envelope(reply)?;
    let decoded_first = decode_unmarked_envelope(first_follow_up)?;
    let decoded_second = decode_unmarked_envelope(second_follow_up)?;
    let checks = [
        (
            "the reply must carry the request correlation",
            decoded_reply.correlation_id() == Some(REQUEST_CORRELATION),
        ),
        (
            "the reply must keep its payload",
            decoded_reply.payload_bytes() == [REPLY_PAYLOAD],
        ),
        (
            "the first follow-up must keep its own correlation",
            decoded_first.correlation_id() == Some(OTHER_CORRELATION),
        ),
        (
            "the first follow-up must keep its payload",
            decoded_first.payload_bytes() == [FIRST_FOLLOW_UP],
        ),
        (
            "the second follow-up must keep its absent correlation",
            decoded_second.correlation_id().is_none(),
        ),
        (
            "the second follow-up must keep its payload",
            decoded_second.payload_bytes() == [SECOND_FOLLOW_UP],
        ),
        (
            "the concurrent push must arrive intact once",
            push.as_ref() == CONCURRENT_PUSH,
        ),
    ];
    if let Some((message, _)) = checks.iter().find(|(_, passed)| !*passed) {
        return Err(TestError::Msg((*message).into()));
    }
    if !closed {
        return Err(TestError::Msg(
            "the connection must close after the push".into(),
        ));
    }
    Ok(())
}
