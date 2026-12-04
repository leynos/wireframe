//! Writing queued push batches through a streaming connection's transport.
//!
//! A write to a peer that stopped reading can stay pending indefinitely, so
//! every push batch is bounded by the shutdown token and, once the peer can no
//! longer be observed, by the actor's idle grace. The read half keeps being
//! polled while the write runs, because this is the last place that can notice
//! a peer which half-closed and then stopped reading.
//!
//! The work lives apart from [`super::stream_dispatch`] so that module stays
//! the state machine — which event arrived and what it means — while this one
//! owns what a push batch costs to write.

use std::io;

use futures::{Sink, Stream, StreamExt};
use tokio::time::Instant;

use super::{
    super::{
        PushWriteDiagnostics,
        envelope::{Envelope, Packet},
        recovery_codec::DecodedItem,
    },
    frames::InboundExpiry,
    push_service::{PushBatch, PushBatchEnd, PushTransport, deliver_pushes, write_bounded},
    recovery::hold_or_end,
    stream_actions::finish_step,
    stream_dispatch::Connection,
    stream_handles::LoopState,
    stream_observed::ObservedAction,
    stream_types::{Event, Step},
};
use crate::{
    codec::FrameCodec,
    connection::{ConnectionActor, PendingPushes},
    frame::FrameMetadata,
    hooks::ErasedProtocolError,
    message::{DecodeWith, EncodeWith},
    request::QueuedBytes,
    serializer::Serializer,
};

impl<S, E, R, K, F> Connection<'_, S, E, R, K, F>
where
    S: Serializer + FrameMetadata<Frame = Envelope> + Send + Sync,
    E: Packet,
    R: Stream<Item = io::Result<DecodedItem<F::Frame>>> + Unpin,
    K: Sink<F::Frame, Error = io::Error> + Unpin + Send,
    F: FrameCodec,
    Envelope: DecodeWith<S> + EncodeWith<S>,
{
    /// Write one batch of queued pushes through the connection's transport.
    ///
    /// A write to a peer that stopped reading can stay pending indefinitely, so
    /// it is bounded by the shutdown token and, once the peer can no longer be
    /// observed, by the idle grace. The read half keeps being polled while the
    /// write runs, because this is the last place that can notice a peer which
    /// half-closed and then stopped reading.
    ///
    /// The write also keeps the inbound read deadline expiring, and an expired
    /// streaming assembly is failed here rather than inside the write: the
    /// write holds the reader, so the reply a failed body owes can only be
    /// forwarded once the batch has been written.
    pub(super) async fn write_pushes(
        &mut self,
        state: &mut LoopState<'_>,
        pushes: PendingPushes<F::Frame>,
        queued: QueuedBytes,
    ) -> io::Result<Step> {
        let read_timeout_ms = self.ctx.read_timeout_ms;
        let serializer = self.ctx.serializer;
        let codec = self.ctx.codec;
        let shutdown = self.shutdown;
        let peer_eof = self.peer_eof;
        let mut evicted = Vec::new();
        let written = {
            let Connection {
                reader,
                sink,
                inbound,
                actor,
                recovery,
                ..
            } = self;
            // A read made while the write is pending is buffered for the next
            // dispatch, unless it reports the end of the stream: that ends the
            // connection now, so a truncation is observed even mid-write.
            let held_reader = &mut **reader;
            let read_at = &mut inbound.pending_since;
            let mut held = held_reader.map(|read: io::Result<DecodedItem<F::Frame>>| {
                // Whatever is read here is buffered, so this is its arrival.
                *read_at = Some(Instant::now());
                read.and_then(|item| hold_or_end(item, recovery))
            });
            let mut transport = PushTransport {
                serializer,
                codec,
                sink,
                pipeline: &mut inbound.pipeline,
                diagnostics: push_diagnostics::<F>(&**actor),
            };
            let batch = PushBatch {
                frames: pushes.frames,
                priority: pushes.priority,
                reader: &mut held,
                pending_frame: &mut inbound.pending,
                expiry: InboundExpiry::new(
                    &mut inbound.message_assembly,
                    &mut inbound.read_deadline,
                    read_timeout_ms,
                    &mut evicted,
                ),
                peer_eof,
                shutdown,
                close: self.close,
            };
            deliver_pushes(&mut transport, &mut **actor, batch).await?
        };
        // The reader is owed the next pass, so a continuously ready push lane
        // cannot win every biased select and starve the client's frames.
        state.serve_read_first = true;
        if let Some(step) = self.batch_end_step(state, written) {
            return Ok(step);
        }
        if evicted.is_empty() {
            return Ok(Step::Continue);
        }
        let dispatch = self
            .dispatch_observed(state, queued, ObservedAction::Expire(evicted))
            .await?;
        Ok(finish_step(dispatch))
    }

    /// The step a completed push batch leaves the loop with.
    ///
    /// A stopped or drained batch ends the connection. A stopped batch may
    /// have left a partial frame on the wire, so the exchange cannot be
    /// resumed, and a drain is flush evidence only once the live exchange has
    /// settled: an aborted body leaves the connection abandoned.
    fn batch_end_step(&self, state: &mut LoopState, ended: PushBatchEnd) -> Option<Step> {
        match ended {
            PushBatchEnd::Continue => None,
            PushBatchEnd::Stopped => {
                state.streams.abort();
                Some(Step::Closed)
            }
            PushBatchEnd::Drained => {
                if !state.streams.is_live() {
                    self.actor.record_flushed();
                }
                state.streams.abort();
                Some(Step::Closed)
            }
        }
    }

    /// Deliver frames still queued when the peer stopped writing.
    ///
    /// Returns whether every frame was written; a write the peer or the
    /// server stopped abandons the frames behind it.
    pub(super) async fn drain_pushes(&mut self) -> io::Result<bool> {
        self.close_with_pushes(Vec::new()).await
    }

    /// Deliver the queued frames, then `closing`, to a connection that is ending.
    ///
    /// The queued frames go first so the frames a protocol supplies for the
    /// close are the last the peer reads. Every write is bounded by the stop
    /// token and the idle grace, so a peer that stopped reading cannot hold a
    /// closing connection open; frames behind an abandoned write are dropped.
    ///
    /// Returns whether every frame was written.
    pub(super) async fn close_with_pushes(&mut self, closing: Vec<F::Frame>) -> io::Result<bool> {
        let serializer = self.ctx.serializer;
        let codec = self.ctx.codec;
        let shutdown = self.shutdown;
        let Connection {
            sink,
            inbound,
            actor,
            ..
        } = self;
        let mut transport = PushTransport {
            serializer,
            codec,
            sink,
            pipeline: &mut inbound.pipeline,
            diagnostics: push_diagnostics::<F>(&**actor),
        };
        let queued = actor.take_pending_pushes();
        if write_bounded(&mut transport, &mut **actor, queued, shutdown).await? {
            write_bounded(
                &mut transport,
                &mut **actor,
                PendingPushes::mixed(closing),
                shutdown,
            )
            .await
        } else {
            Ok(false)
        }
    }
}

/// Classify one push-lane poll for the loop.
pub(super) fn push_event<T>(pushes: Option<PendingPushes<T>>) -> Event<T> {
    pushes.map_or(Event::LanesIdle, Event::Pushes)
}

/// Identity this connection reports when it abandons a push write.
pub(super) const fn push_diagnostics<F>(
    actor: &ConnectionActor<Envelope, ErasedProtocolError, F::Frame>,
) -> PushWriteDiagnostics
where
    F: FrameCodec,
{
    PushWriteDiagnostics::new(actor.connection_id(), actor.peer_addr())
}
