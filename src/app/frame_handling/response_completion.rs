//! Completion callbacks owed after a prepared connection's response body.
//!
//! A completed reply ends with its protocol terminator, if it streamed; then
//! the follow-ups it composed; and finally the completion hook. A failed reply
//! reports the protocol error and writes no follow-ups, and a cancelled one
//! writes nothing and runs no hook. Keeping this sequence separate from
//! [`forward_response`](super::forward_response) leaves the response forwarding
//! itself readable.

use futures::Sink;

use super::{CompletionSequence, ResponseContext};
use crate::{
    app::{
        Envelope,
        codec_driver::{ActorFrameSink, send_native_frame},
    },
    codec::FrameCodec,
    connection::{FrameSink, ResponseOutcome, TerminatorCorrelation, WriteOutcome},
    message::EncodeWith,
    serializer::Serializer,
};

/// Run the completion sequence a delivered response owes.
///
/// [`CompletionSequence`] names the order — error, terminator, follow-ups,
/// completion — and this unit executes it against the pipeline that owns the
/// connection's callbacks. A terminator or follow-up abandoned by shutdown
/// suppresses the completion hook, because the connection is closing and half
/// a response must not report completion.
pub(super) async fn complete_response<S, K, F>(
    ctx: &mut ResponseContext<'_, S, K, F>,
    is_streaming: bool,
    outcome: ResponseOutcome,
    follow_ups: Vec<Envelope>,
) -> std::io::Result<ResponseOutcome>
where
    S: Serializer + Send + Sync,
    K: Sink<F::Frame, Error = std::io::Error> + Unpin + Send,
    F: FrameCodec,
    Envelope: EncodeWith<S>,
{
    let sequence = CompletionSequence::for_outcome(outcome, is_streaming);
    // A failed stream stopped on a protocol error. Reporting it before the
    // completion hook keeps both callbacks on the connection's single hook
    // owner and context; the actor cannot dispatch it because it deliberately
    // holds no protocol reference of its own.
    if sequence.reports_error() {
        ctx.pipeline.handle_error();
    }
    // The pipeline owns the connection's context, so every callback below sees
    // the same connection identifier as `before_send`.
    if sequence.writes_terminator() {
        // The protocol terminator is a complete codec frame. Writing it
        // unchanged preserves metadata a custom codec adds outside the payload,
        // and running it through the sink's `before_send` hook matches
        // application frames. The pipeline's construction selected the
        // preserving policy for this path.
        debug_assert_eq!(
            ctx.pipeline.terminator_correlation(),
            TerminatorCorrelation::PREPARED,
            "a prepared connection never restamps a codec-frame terminator"
        );
        let abandoned = match ctx.pipeline.stream_end_frame() {
            Some(frame) => !write_terminator::<S, K, F>(ctx, frame).await?,
            None => false,
        };
        if abandoned {
            return Ok(ResponseOutcome::Cancelled);
        }
    }
    // A failed reply produced no follow-ups to write, and a cancelled one
    // belongs to a closing connection. Only a completed reply owes them.
    if outcome == ResponseOutcome::Completed
        && !write_follow_ups::<S, K, F>(ctx, follow_ups).await?
    {
        return Ok(ResponseOutcome::Cancelled);
    }
    // A cancelled response belongs to a closing connection: its completion
    // hook must not run, matching the actor's own shutdown behaviour.
    if sequence.completes() {
        ctx.pipeline.on_command_end();
    }
    Ok(outcome)
}

/// Write the protocol terminator under the actor's write bounds.
///
/// Returns `true` when the frame reached the sink. The terminator follows a
/// response the peer was reading, but the peer may stop reading before this
/// last frame, and an unbounded write would then pin a graceful drain after the
/// response itself completed. The frame is therefore written through the same
/// bound as every buffered frame: a stalled write is abandoned at shutdown or
/// once the peer's idle grace expires, and an abandoned terminator suppresses
/// the completion hook.
async fn write_terminator<S, K, F>(
    ctx: &mut ResponseContext<'_, S, K, F>,
    mut frame: F::Frame,
) -> std::io::Result<bool>
where
    S: Serializer + Send + Sync,
    K: Sink<F::Frame, Error = std::io::Error> + Unpin + Send,
    F: FrameCodec,
    Envelope: EncodeWith<S>,
{
    // A prepared connection's terminator is a complete codec frame, so its
    // pipeline's preserving policy applies: it is written unchanged and never
    // restamped.
    ctx.pipeline
        .terminator_correlation()
        .apply_codec_frame(&mut frame);
    let writing = send_native_frame::<K, F>(&mut *ctx.sink, &mut *ctx.pipeline, frame);
    // A terminator is one physical frame written straight to the transport, so
    // it has no finer progress to report than the write itself completing.
    let outcome = ctx.actor.write_frame_bounded(writing, None).await?;
    Ok(outcome == WriteOutcome::Written)
}

/// Write the frames a completed reply owes after its terminator.
///
/// Each follow-up is a complete application envelope, so it passes through the
/// same fragmentation, serialization, `wrap_payload`, `before_send` hook and
/// response metrics as a reply frame. It is deliberately not stamped with the
/// request correlation: the identifier the handler supplied, including none,
/// is the one that reaches the wire.
///
/// Each write is bounded like the terminator's, so shutdown and the peer's
/// idle grace abandon a follow-up the transport will not accept. Returns
/// `false` for an abandoned write; a transport failure returns its error.
async fn write_follow_ups<S, K, F>(
    ctx: &mut ResponseContext<'_, S, K, F>,
    follow_ups: Vec<Envelope>,
) -> std::io::Result<bool>
where
    S: Serializer + Send + Sync,
    K: Sink<F::Frame, Error = std::io::Error> + Unpin + Send,
    F: FrameCodec,
    Envelope: EncodeWith<S>,
{
    for envelope in follow_ups {
        let mut sink = ActorFrameSink::new(
            ctx.serializer,
            ctx.codec,
            &mut *ctx.sink,
            &mut *ctx.pipeline,
        );
        // The sink can split one envelope across fragments, so accepting a
        // physical write renews the actor's idle grace for the next.
        let progress = sink.progress();
        let writing = sink.send_frame(envelope);
        let outcome = ctx
            .actor
            .write_frame_bounded(writing, progress.as_deref())
            .await?;
        if outcome != WriteOutcome::Written {
            return Ok(false);
        }
    }
    Ok(true)
}
