//! Driving a reply through the connection actor and transport.
//!
//! [`drive_through_actor`] installs a reply on the actor's output source, and
//! [`write_terminator`] writes the protocol terminator under the actor's write
//! bounds. They live apart from [`super::response`] so that module stays within
//! the repository's module limit.

use std::io;

use futures::Sink;
use tokio::time::Instant;

use super::response::DeliverySpan;
use crate::{
    app::{
        Envelope,
        codec_driver::{ActorFrameSink, send_native_frame},
    },
    codec::FrameCodec,
    connection::{ResponseOutcome, WriteOutcome},
    hooks::ErasedProtocolError,
    message::EncodeWith,
    response::{Response, WireframeError},
    serializer::Serializer,
};

/// Install `response` on the actor and drive it through the connection sink.
///
/// `deadline` is the reply's graceful limit, checked after each frame's
/// `before_send` hook; it is absent when the reply carries no bound.
pub(super) async fn drive_through_actor<S, K, F>(
    ctx: &mut super::ResponseContext<'_, S, K, F>,
    delivery: &DeliverySpan,
    response: Response<Envelope, ErasedProtocolError>,
    deadline: Option<Instant>,
) -> io::Result<ResponseOutcome>
where
    S: Serializer + Send + Sync,
    K: Sink<F::Frame, Error = io::Error> + Unpin + Send,
    F: FrameCodec,
    Envelope: EncodeWith<S>,
{
    let mut sink = ActorFrameSink::new(
        ctx.serializer,
        ctx.codec,
        &mut *ctx.sink,
        &mut *ctx.pipeline,
    )
    .with_deadline(deadline);
    ctx.actor
        .install_response(response, delivery.correlation_id, &mut sink)
        .await
        .map_err(install_error)
}

/// Write the protocol terminator under the actor's write bounds.
///
/// Returns `true` when the frame reached the sink. The terminator follows a
/// response the peer was reading, but the peer may stop reading before this
/// last frame, and an unbounded write would then pin a graceful drain after the
/// response itself completed. The frame is therefore written through the same
/// bound as every buffered frame: a stalled write is abandoned at shutdown or
/// once the peer's idle grace expires, and an abandoned terminator suppresses
/// the completion hook. `deadline` bounds the frame's `before_send` hook and
/// send as the reply's own frames are bounded.
pub(super) async fn write_terminator<S, K, F>(
    ctx: &mut super::ResponseContext<'_, S, K, F>,
    mut frame: F::Frame,
    deadline: Option<Instant>,
) -> io::Result<bool>
where
    S: Serializer + Send + Sync,
    K: Sink<F::Frame, Error = io::Error> + Unpin + Send,
    F: FrameCodec,
    Envelope: EncodeWith<S>,
{
    // A prepared connection's terminator is a complete codec frame, so its
    // pipeline's preserving policy applies: it is written unchanged and never
    // restamped.
    ctx.pipeline
        .terminator_correlation()
        .apply_codec_frame(&mut frame);
    let writing = send_native_frame::<K, F>(&mut *ctx.sink, &mut *ctx.pipeline, frame, deadline);
    // A terminator is one physical frame written straight to the transport, so
    // it has no finer progress to report than the write itself completing.
    let outcome = ctx.actor.write_frame_bounded(writing, None).await?;
    Ok(outcome == WriteOutcome::Written)
}

/// Convert an actor installation failure into the inbound loop's I/O error.
fn install_error(failure: WireframeError<ErasedProtocolError>) -> io::Error {
    match failure {
        WireframeError::Io(error) => error,
        other => io::Error::other(format!("failed to install handler response: {other:?}")),
    }
}
