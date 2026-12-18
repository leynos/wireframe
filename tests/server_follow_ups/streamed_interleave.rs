//! A concurrent push interleaves between streamed reply frames.
//!
//! The reply stream pauses after its first frame. The client reads that frame,
//! the test queues a push, and only the arrival of the push releases the next
//! reply frame. The observed order is reply, push, reply, terminator,
//! follow-up, follow-up: the push interleaves at a frame boundary and no frame
//! is spliced into another.

use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, PoisonError},
    task::{Context, Poll},
};

use bytes::Bytes;
use futures::{Stream, StreamExt};
use tokio::{
    io::{AsyncWriteExt, DuplexStream, duplex},
    sync::oneshot,
    time::timeout,
};
use tokio_util::codec::Framed;
use wireframe::{
    WireframeError,
    app::{Envelope, ResponseHandler, WireframeApp},
    codec::FrameCodec,
    correlation::CorrelatableFrame,
    response::{FrameStream, Response},
};
use wireframe_testing::{TestError, TestResult};

use super::gated_support::HandleCapture;
use crate::{
    CONCURRENT_PUSH,
    FIRST_FOLLOW_UP,
    GATED_BUFFER,
    OTHER_CORRELATION,
    REQUEST_CORRELATION,
    SECOND_FOLLOW_UP,
    harness::{
        ROUTE,
        STEP_TIMEOUT,
        build_request,
        client_codec,
        decode_unmarked_envelope,
        next_frame,
    },
};

/// The first streamed reply frame on the wire: stamped with the request id.
fn streamed_response_frames() -> [Envelope; 2] {
    [
        Envelope::new(ROUTE, Some(REQUEST_CORRELATION), vec![1]),
        Envelope::new(ROUTE, Some(REQUEST_CORRELATION), vec![2]),
    ]
}

/// Reply stream that pauses after its first frame until released.
///
/// The pause is the explicit checkpoint: the actor must return to its select
/// loop between the two frames, which is where a queued push can be written.
struct CheckpointStream {
    /// Reply frames still to yield.
    frames: std::collections::VecDeque<Envelope>,
    /// Release signal for the pause after the first frame.
    release: Option<oneshot::Receiver<()>>,
    /// Whether the stream is paused between frames.
    waiting: bool,
}

impl CheckpointStream {
    /// Build a stream that pauses after its first frame until `release` fires.
    fn new(frames: [Envelope; 2], release: oneshot::Receiver<()>) -> Self {
        Self {
            frames: frames.into_iter().collect(),
            release: Some(release),
            waiting: false,
        }
    }
}

impl Stream for CheckpointStream {
    type Item = Result<Envelope, WireframeError<()>>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.waiting {
            let released = self
                .release
                .as_mut()
                .is_none_or(|receiver| matches!(Pin::new(receiver).poll(cx), Poll::Ready(_)));
            if !released {
                return Poll::Pending;
            }
            self.release = None;
            self.waiting = false;
        }
        let Some(frame) = self.frames.pop_front() else {
            return Poll::Ready(None);
        };
        // Pause after the first of two frames, so the actor polls its push
        // lanes before the second reply frame is produced.
        if self.frames.len() == 1 {
            self.waiting = true;
        }
        Poll::Ready(Some(Ok(frame)))
    }
}

/// Build the prepared app, connect a duplex client, and send one request.
async fn connect_prepared(
    handler: ResponseHandler<Envelope>,
    capture: &HandleCapture,
) -> TestResult<(
    DuplexStream,
    wireframe::test_helpers::ServerTaskGuard<std::io::Result<()>>,
)> {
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
    let connection = wireframe::test_helpers::ServerTaskGuard::new(tokio::spawn(async move {
        prepared_template.handle_connection_result(server).await
    }));
    Ok((client, connection))
}

/// Build the handler whose reply stream pauses until its checkpoint releases.
fn checkpoint_handler(release_rx: oneshot::Receiver<()>) -> ResponseHandler<Envelope> {
    let release_slot = Arc::new(Mutex::new(Some(release_rx)));
    Arc::new(move |_request: &Envelope, _| {
        let taken = release_slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        Box::pin(async move {
            let receiver = taken.expect("the checkpoint receiver is installed once");
            let stream: FrameStream<Envelope, ()> =
                Box::pin(CheckpointStream::new(streamed_response_frames(), receiver));
            Response::Stream(stream).with_follow_ups([
                Envelope::new(ROUTE, Some(OTHER_CORRELATION), vec![FIRST_FOLLOW_UP]),
                Envelope::new(ROUTE, None, vec![SECOND_FOLLOW_UP]),
            ])
        })
    })
}

/// A push can interleave between two streamed reply frames, at the boundary.
#[tokio::test]
async fn a_concurrent_push_interleaves_between_streamed_reply_frames() -> TestResult {
    let capture = HandleCapture::default();
    let (release_tx, release_rx) = oneshot::channel();
    let handler = checkpoint_handler(release_rx);
    let (mut client, connection) = connect_prepared(handler, &capture).await?;
    let (frames, outcome) = connection
        .run_and_join_within(STEP_TIMEOUT, async move {
            client.write_all(&build_request(ROUTE)?).await?;
            let mut frames = Framed::new(client, client_codec().decoder());
            let first_reply = next_frame(&mut frames).await?;

            let handle = capture.handle()?;
            tokio::spawn(async move {
                handle
                    .push_high_priority(Bytes::from_static(CONCURRENT_PUSH))
                    .await
            })
            .await
            .map_err(|_| TestError::Msg("the push task panicked".into()))?
            .map_err(|error| TestError::Msg(format!("the push was rejected: {error:?}")))?;

            // The stream is still paused, so the next frame can only be the
            // push. Its arrival proves the interleave happened at a frame
            // boundary.
            let push = next_frame(&mut frames).await?;
            release_tx
                .send(())
                .map_err(|()| TestError::Msg("the checkpoint was already released".into()))?;

            let second_reply = next_frame(&mut frames).await?;
            let terminator = next_frame(&mut frames).await?;
            let first_follow_up = next_frame(&mut frames).await?;
            let second_follow_up = next_frame(&mut frames).await?;
            frames.get_mut().shutdown().await?;
            let end = timeout(STEP_TIMEOUT, frames.next())
                .await
                .map_err(|_| TestError::Msg("the connection did not close".into()))?
                .transpose()
                .map_err(TestError::from)?;
            Ok::<_, TestError>((
                first_reply,
                push,
                second_reply,
                terminator,
                first_follow_up,
                second_follow_up,
                end,
            ))
        })
        .await?;
    match outcome {
        wireframe::test_helpers::JoinOutcome::Finished(result) => result?,
        wireframe::test_helpers::JoinOutcome::Failed(_) => {
            return Err(TestError::Msg("the connection task panicked".into()));
        }
        wireframe::test_helpers::JoinOutcome::TimedOut => {
            return Err(TestError::Msg("the connection task did not finish".into()));
        }
    }
    let (first_reply, push, second_reply, terminator, first_follow_up, second_follow_up, end) =
        frames;

    assert_streamed_gated_frames(
        &[
            &first_reply,
            &push,
            &second_reply,
            &terminator,
            &first_follow_up,
            &second_follow_up,
        ],
        end.is_none(),
    )
}

/// One classified frame from the streamed gated exchange.
enum GatedFrame {
    /// A reply frame carrying the request correlation.
    Reply(Envelope),
    /// The concurrent push.
    Push,
    /// The protocol terminator.
    Terminator,
    /// A follow-up carrying its own identifier.
    FollowUp(Envelope),
}

impl GatedFrame {
    /// Short label used in a mismatch message.
    const fn label(&self) -> &'static str {
        match self {
            Self::Reply(_) => "reply",
            Self::Push => "push",
            Self::Terminator => "terminator",
            Self::FollowUp(_) => "follow-up",
        }
    }
}

/// Classify one frame by its bytes and its decoded envelope.
fn classify_gated(frame: &Bytes) -> TestResult<GatedFrame> {
    if frame.as_ref() == b"END" {
        return Ok(GatedFrame::Terminator);
    }
    if frame.as_ref() == CONCURRENT_PUSH {
        return Ok(GatedFrame::Push);
    }
    let decoded = decode_unmarked_envelope(frame)?;
    if decoded.correlation_id() == Some(REQUEST_CORRELATION) {
        Ok(GatedFrame::Reply(decoded))
    } else {
        Ok(GatedFrame::FollowUp(decoded))
    }
}

/// Require reply, push, reply, terminator, follow-up, follow-up, in order.
///
/// The push is pinned between the two reply frames because the gate held the
/// second frame until the push had been queued. Every frame must decode
/// intact, and the push must arrive exactly once.
fn assert_streamed_gated_frames(frames: &[&Bytes], closed: bool) -> TestResult {
    let classified = frames
        .iter()
        .map(|frame| classify_gated(frame))
        .collect::<TestResult<Vec<_>>>()?;
    let labels: Vec<&str> = classified.iter().map(GatedFrame::label).collect();
    if labels
        != [
            "reply",
            "push",
            "reply",
            "terminator",
            "follow-up",
            "follow-up",
        ]
    {
        return Err(TestError::Msg(format!(
            "unexpected frame order: {labels:?}"
        )));
    }
    assert_streamed_contents(&classified)?;
    if !closed {
        return Err(TestError::Msg(
            "the connection must close after the push".into(),
        ));
    }
    Ok(())
}

/// Require intact, correctly identified streamed reply and follow-up frames.
fn assert_streamed_contents(classified: &[GatedFrame]) -> TestResult {
    let expected = streamed_response_frames();
    let replies: Vec<&Envelope> = classified
        .iter()
        .filter_map(|frame| match frame {
            GatedFrame::Reply(envelope) => Some(envelope),
            _ => None,
        })
        .collect();
    let follow_ups: Vec<&Envelope> = classified
        .iter()
        .filter_map(|frame| match frame {
            GatedFrame::FollowUp(envelope) => Some(envelope),
            _ => None,
        })
        .collect();
    let checks = [
        (
            "the first reply frame must be intact and carry the request id",
            replies.first().copied() == Some(&expected[0]),
        ),
        (
            "the second reply frame must be intact and carry the request id",
            replies.get(1).copied() == Some(&expected[1]),
        ),
        (
            "the first follow-up must keep its own correlation",
            follow_ups
                .first()
                .is_some_and(|frame| frame.correlation_id() == Some(OTHER_CORRELATION)),
        ),
        (
            "the first follow-up must keep its payload",
            follow_ups
                .first()
                .is_some_and(|frame| frame.payload_bytes() == [FIRST_FOLLOW_UP]),
        ),
        (
            "the second follow-up must keep its absent correlation",
            follow_ups
                .get(1)
                .is_some_and(|frame| frame.correlation_id().is_none()),
        ),
        (
            "the second follow-up must keep its payload",
            follow_ups
                .get(1)
                .is_some_and(|frame| frame.payload_bytes() == [SECOND_FOLLOW_UP]),
        ),
    ];
    if let Some((message, _)) = checks.iter().find(|(_, passed)| !*passed) {
        return Err(TestError::Msg((*message).into()));
    }
    Ok(())
}
