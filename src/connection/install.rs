//! Installation of a handler response on the connection actor.
//!
//! A composed response is split before installation. Immediate replies write
//! their follow-ups in one batch, before the completion hook; streamed and
//! multi-packet replies keep them pending until the actor-owned terminator has
//! been emitted. Keeping the split apart from the drive loop leaves that loop
//! focused on scheduling.

use std::io;

use tokio::sync::mpsc;

use super::{ConnectionActor, FrameSink, PushSink, ResponseOutcome, drive::ResponseBatch};
use crate::{
    app::Packet,
    correlation::CorrelatableFrame,
    push::FrameLike,
    response::{FrameStream, Response, WireframeError},
};

/// A reply and the frames it owes after it, split from a composition.
struct SplitResponse<F, E> {
    /// The reply, delivered first.
    reply: Response<F, E>,
    /// Frames written after the reply, in order.
    follow_ups: Vec<F>,
}

/// A reply the actor drives as a source rather than writing in one batch.
enum StoredReply<F, E> {
    /// A response stream with the follow-ups it owes.
    Stream {
        /// Frames produced by the stream.
        stream: FrameStream<F, E>,
        /// Frames written after the stream's terminator.
        follow_ups: Vec<F>,
    },
    /// A multi-packet channel with the follow-ups it owes.
    MultiPacket {
        /// Frames produced by the channel.
        receiver: mpsc::Receiver<F>,
        /// Frames written after the channel's terminator.
        follow_ups: Vec<F>,
    },
}

impl<F, E, P> ConnectionActor<F, E, P>
where
    F: FrameLike + CorrelatableFrame + Packet,
    E: std::fmt::Debug,
    P: FrameLike,
{
    /// Install a handler response and drive it to completion.
    ///
    /// `Single`, `Vec`, and `Empty` responses complete immediately: they are
    /// emitted without a stream terminator and `on_command_end` runs once. A
    /// write abandoned by shutdown or by the peer's idle grace reports
    /// [`ResponseOutcome::Cancelled`] and skips the hook.
    /// `Stream` and `MultiPacket` reuse the existing setters, so the usual
    /// mutual-exclusion rules apply, and are then driven by
    /// [`drive_response`](Self::drive_response).
    ///
    /// A [`Response::WithFollowUps`] composition is split first. Immediate
    /// replies write their follow-ups in the same batch, without the request
    /// correlation stamp; streamed and multi-packet replies store them until
    /// their terminator has been emitted, then run the completion hook. A
    /// failed, cancelled or cleared response discards them.
    ///
    /// # Errors
    ///
    /// Returns [`WireframeError::Io`] when another output is already active or
    /// the sink fails.
    pub(crate) async fn install_response<S>(
        &mut self,
        response: Response<F, E>,
        correlation_id: Option<u64>,
        sink: &mut S,
    ) -> Result<ResponseOutcome, WireframeError<E>>
    where
        S: FrameSink<F> + PushSink<P> + Send,
    {
        // Diagnostics for a stalled response report the request it belonged to.
        self.response_correlation = correlation_id;
        let (reply, follow_ups) = response.into_reply_and_follow_ups();
        self.install_split_response(SplitResponse { reply, follow_ups }, correlation_id, sink)
            .await
    }

    /// Install a reply already split from the frames it owes after it.
    ///
    /// `Single`, `Vec` and `Empty` replies emit their follow-ups in the same
    /// batch as the reply, before the completion hook. `Stream` and
    /// `MultiPacket` replies store them until their terminator is emitted.
    ///
    /// # Errors
    ///
    /// Returns [`WireframeError::Io`] when another output is already active or
    /// the sink fails.
    async fn install_split_response<S>(
        &mut self,
        split: SplitResponse<F, E>,
        correlation_id: Option<u64>,
        sink: &mut S,
    ) -> Result<ResponseOutcome, WireframeError<E>>
    where
        S: FrameSink<F> + PushSink<P> + Send,
    {
        let SplitResponse { reply, follow_ups } = split;
        match reply {
            Response::Single(frame) => {
                let batch = ResponseBatch {
                    replies: vec![frame],
                    follow_ups,
                };
                self.install_immediate(batch, correlation_id, sink).await
            }
            Response::Vec(frames) => {
                let batch = ResponseBatch {
                    replies: frames,
                    follow_ups,
                };
                self.install_immediate(batch, correlation_id, sink).await
            }
            Response::Empty => {
                let batch = ResponseBatch {
                    replies: Vec::new(),
                    follow_ups,
                };
                self.install_immediate(batch, correlation_id, sink).await
            }
            Response::Stream(stream) => {
                let stored = StoredReply::Stream { stream, follow_ups };
                self.drive_stored(stored, correlation_id, sink).await
            }
            Response::MultiPacket(receiver) => {
                let stored = StoredReply::MultiPacket {
                    receiver,
                    follow_ups,
                };
                self.drive_stored(stored, correlation_id, sink).await
            }
            // The split helper flattens every composition before this point,
            // so this arm is unreachable through `install_response`. Handling
            // it by flattening again keeps the match total without a panic if
            // that invariant ever changes.
            Response::WithFollowUps {
                reply: inner_reply,
                follow_ups: inner,
            } => {
                let (flattened_reply, mut merged) = inner_reply.into_reply_and_follow_ups();
                merged.extend(inner);
                merged.extend(follow_ups);
                let flattened = SplitResponse {
                    reply: flattened_reply,
                    follow_ups: merged,
                };
                Box::pin(self.install_split_response(flattened, correlation_id, sink)).await
            }
        }
    }

    /// Write an immediate reply and its follow-ups, then run completion.
    async fn install_immediate<S>(
        &mut self,
        batch: ResponseBatch<F>,
        correlation_id: Option<u64>,
        sink: &mut S,
    ) -> Result<ResponseOutcome, WireframeError<E>>
    where
        S: FrameSink<F> + PushSink<P> + Send,
    {
        let outcome = self
            .emit_response_frames(batch, correlation_id, sink)
            .await?;
        Ok(self.finish_immediate_response(outcome))
    }

    /// Store a streaming reply, drive it, then discard any unemitted
    /// follow-ups.
    async fn drive_stored<S>(
        &mut self,
        stored: StoredReply<F, E>,
        correlation_id: Option<u64>,
        sink: &mut S,
    ) -> Result<ResponseOutcome, WireframeError<E>>
    where
        S: FrameSink<F> + PushSink<P> + Send,
    {
        self.response_failed = false;
        match stored {
            StoredReply::Stream { stream, follow_ups } => {
                self.set_response(Some(stream))
                    .map_err(output_state_error)?;
                self.pending_follow_ups = follow_ups;
            }
            StoredReply::MultiPacket {
                receiver,
                follow_ups,
            } => {
                self.set_multi_packet_with_correlation(Some(receiver), correlation_id)
                    .map_err(output_state_error)?;
                self.pending_follow_ups = follow_ups;
            }
        }
        let outcome = self.drive_response(sink).await;
        // The response is finished or abandoned either way, so follow-ups it
        // did not emit must not leak into the next one.
        self.pending_follow_ups = Vec::new();
        outcome
    }
}

/// Translate the public state error into the actor's I/O error channel.
fn output_state_error<E>(error: super::ConnectionStateError) -> WireframeError<E> {
    WireframeError::Io(io::Error::new(io::ErrorKind::InvalidInput, error))
}
