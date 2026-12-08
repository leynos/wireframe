//! Installation of a handler response on the connection actor.
//!
//! A composed response is split before installation. Immediate replies write
//! their follow-ups in one batch, before the completion hook; streamed and
//! multi-packet replies keep them pending until the actor-owned terminator has
//! been emitted. Keeping the split apart from the drive loop leaves that loop
//! focused on scheduling.

use std::io;

use log::warn;
use tokio::sync::mpsc;

use super::{ConnectionActor, FrameSink, PushSink, ResponseOutcome, drive::ResponseBatch};
use crate::{
    app::Packet,
    correlation::CorrelatableFrame,
    push::FrameLike,
    response::{FrameStream, Response, WireframeError},
};

/// A reply that carries no composition.
///
/// [`Response::WithFollowUps`] is flattened by [`Reply::split`] before a reply
/// reaches this type, so the installer cannot see a second composition and
/// needs no recursive fallback. The invariant is enforced by the type rather
/// than by convention.
enum Reply<F, E> {
    /// One frame.
    Single(F),
    /// A pre-built list of frames.
    Vec(Vec<F>),
    /// A stream of frames.
    Stream(FrameStream<F, E>),
    /// A channel of frames.
    MultiPacket(mpsc::Receiver<F>),
    /// No reply frames.
    Empty,
}

impl<F, E> Reply<F, E> {
    /// Split `response` into a composition-free reply and its follow-ups.
    ///
    /// Nested compositions flatten in delivery order: an inner reply's
    /// follow-ups precede those attached around it.
    fn split(response: Response<F, E>) -> (Self, Vec<F>) {
        match response {
            Response::Single(frame) => (Self::Single(frame), Vec::new()),
            Response::Vec(frames) => (Self::Vec(frames), Vec::new()),
            Response::Stream(stream) => (Self::Stream(stream), Vec::new()),
            Response::MultiPacket(receiver) => (Self::MultiPacket(receiver), Vec::new()),
            Response::Empty => (Self::Empty, Vec::new()),
            Response::WithFollowUps { reply, follow_ups } => {
                let (flattened, mut inner) = Self::split(*reply);
                inner.extend(follow_ups);
                (flattened, inner)
            }
            // `split_delivery` peels close requests before this point. The
            // arm keeps the match total and drops only the request.
            Response::CloseAfter { reply, .. } => Self::split(*reply),
        }
    }
}

/// A reply and the frames it owes after it, split from a composition.
struct SplitResponse<F, E> {
    /// The reply, delivered first.
    reply: Reply<F, E>,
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
    /// A [`Response::WithFollowUps`] composition and a
    /// [`Response::CloseAfter`] request are split first. Immediate replies
    /// write their follow-ups in the same batch, without the request
    /// correlation stamp; streamed and multi-packet replies store them until
    /// their terminator has been emitted, then run the completion hook. A
    /// failed, cancelled or cleared response discards them. The close, if any,
    /// applies after the reply's delivery.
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
        let (reply, follow_ups, close) = response.split_delivery();
        let (flattened, mut inner) = Reply::split(reply);
        inner.extend(follow_ups);
        let outcome = self
            .install_split_response(
                SplitResponse {
                    reply: flattened,
                    follow_ups: inner,
                },
                correlation_id,
                sink,
            )
            .await?;
        // A close the handler asked for applies once the reply has been
        // delivered, however that delivery ended.
        if let Err(error) = self.close_after_reply(close) {
            // A standalone actor has no connection to close; the caller that
            // owns its lifetime must know the request could not be recorded.
            warn!("the reply's close could not be recorded: {error}");
        }
        Ok(outcome)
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
            Reply::Single(frame) => {
                let batch = ResponseBatch {
                    replies: vec![frame],
                    follow_ups,
                };
                self.install_immediate(batch, correlation_id, sink).await
            }
            Reply::Vec(frames) => {
                let batch = ResponseBatch {
                    replies: frames,
                    follow_ups,
                };
                self.install_immediate(batch, correlation_id, sink).await
            }
            Reply::Empty => {
                let batch = ResponseBatch {
                    replies: Vec::new(),
                    follow_ups,
                };
                self.install_immediate(batch, correlation_id, sink).await
            }
            Reply::Stream(stream) => {
                let stored = StoredReply::Stream { stream, follow_ups };
                self.drive_stored(stored, correlation_id, sink).await
            }
            Reply::MultiPacket(receiver) => {
                let stored = StoredReply::MultiPacket {
                    receiver,
                    follow_ups,
                };
                self.drive_stored(stored, correlation_id, sink).await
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

    /// Store a streaming reply with its follow-ups, then drive it.
    ///
    /// The follow-ups live on the active output, so a completed, failed or
    /// abandoned response drops any it did not emit when that output is
    /// cleared or replaced.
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
                self.set_response_with_follow_ups(stream, follow_ups)
                    .map_err(output_state_error)?;
            }
            StoredReply::MultiPacket {
                receiver,
                follow_ups,
            } => {
                self.set_multi_packet_with_follow_ups(receiver, correlation_id, follow_ups)
                    .map_err(output_state_error)?;
            }
        }
        self.drive_response(sink).await
    }
}

/// Translate the public state error into the actor's I/O error channel.
fn output_state_error<E>(error: super::ConnectionStateError) -> WireframeError<E> {
    WireframeError::Io(io::Error::new(io::ErrorKind::InvalidInput, error))
}
