//! Peer-observed dispatch of the actions that produce a reply.
//!
//! A reply may stream for an unbounded time, so waiting for one before reading
//! the next inbound frame would hide a peer that has already gone away: the
//! connection task, its gauge guard, and the server drain would then stay
//! pending forever. Every action that writes, drains, or closes a reply
//! therefore polls the read half alongside itself.
//!
//! These actions live apart from [`super::stream_dispatch`] because the loop's
//! state machine and the actions it schedules together outgrew the
//! repository's module limit.

use std::io;

use bytes::Bytes;
use futures::{Sink, Stream, StreamExt};
use tokio::time::Instant;

use super::{
    super::{
        envelope::{Envelope, Packet},
        frame_handling::Dispatch,
        recovery_codec::DecodedItem,
    },
    actor::observe_peer,
    peer_watch::{PeerObservation, PeerWatch, handle_watching_peer},
    recovery::{hold_or_end, settle_dispatch},
    stream_actions::{drain_parked, fail_body_ending_with},
    stream_dispatch::Connection,
    stream_frame::dispatch_frame,
    stream_handles::{ChunkBudget, DispatchHandles, LoopState},
};
use crate::{
    codec::FrameCodec,
    frame::FrameMetadata,
    message::{DecodeWith, EncodeWith},
    message_assembler::StreamingAssemblyId,
    request::QueuedBytes,
    serializer::Serializer,
};

/// One reply-producing action that must not hide a peer that went away.
pub(super) enum ObservedAction<'a, T> {
    /// Dispatch one inbound frame.
    Frame(&'a T),
    /// Answer the messages parked behind a live request body.
    Drain,
    /// Forward the reply of a handler that resolved while the loop waited.
    Handler(Option<Bytes>),
    /// Fail the live body, forwarding whatever reply it still produced.
    FailBody(io::Error),
    /// Fail the bodies whose assemblies expired, forwarding their replies.
    Expire(Vec<StreamingAssemblyId>),
}

impl<S, E, R, K, F> Connection<'_, S, E, R, K, F>
where
    S: Serializer + FrameMetadata<Frame = Envelope> + Send + Sync,
    E: Packet,
    R: Stream<Item = io::Result<DecodedItem<F::Frame>>> + Unpin,
    K: Sink<F::Frame, Error = io::Error> + Unpin + Send,
    F: FrameCodec,
    Envelope: DecodeWith<S> + EncodeWith<S>,
{
    /// Run one reply-producing action while watching the peer's read half.
    ///
    /// Every action here writes, drains, or closes a reply that may stream for
    /// an unbounded time, so each polls the reader alongside itself. Without
    /// that, a peer that half-closed is never observed, the actor's bounded
    /// peer-close drain is never armed, and a producer that stops yielding
    /// keeps the connection alive with nobody left to answer.
    pub(super) async fn dispatch_observed(
        &mut self,
        state: &mut LoopState<'_>,
        queued: QueuedBytes,
        action: ObservedAction<'_, F::Frame>,
    ) -> io::Result<Dispatch> {
        // A close may be requested between the loop's step boundary and this
        // action. Once it is, no inbound frame may be dispatched, so the
        // terminal exchange takes over and the reader is not polled at all.
        if self.is_closing() {
            // A frame read before the close is discarded: no request may be
            // served after it, and the loop carries the close out at its next
            // step. The live reply still takes the terminal exchange.
            if let ObservedAction::Frame(_) = action {
                return Ok(Dispatch::Continue);
            }
            return self.dispatch_terminal(state, queued, action).await;
        }
        // Built from field borrows rather than through `handles`, because the
        // reader and its buffered frame must stay reachable for the action.
        let handles = DispatchHandles {
            assembly: &mut self.inbound.message_assembly,
            pipeline: &mut self.inbound.pipeline,
            sink: &mut *self.sink,
            actor: &mut *self.actor,
            queued,
            ctx: self.ctx,
            wait: self.wait,
            close: self.close,
        };
        let (unobserved, cause) = observe_peer(handles.actor, self.peer_eof);
        let observation = PeerObservation::new(self.peer_eof, &unobserved, &cause);
        let pending = &mut self.inbound.pending;
        // A read made while the action runs is buffered for the next dispatch,
        // unless it reports the end of the stream: a truncation ends the
        // connection now, so a pending response cannot outlive its peer.
        let recovery = &self.recovery;
        let read_at = &mut self.inbound.pending_since;
        let mut held = (&mut *self.reader).map(|read: io::Result<DecodedItem<F::Frame>>| {
            // Whatever is read here is buffered, so this is its arrival.
            *read_at = Some(Instant::now());
            read.and_then(|item| hold_or_end(item, recovery))
        });
        // One action is chosen here, so the peer watch is entered once for
        // whichever reply the loop asked for.
        let handling = run_action(action, state, handles);
        // The close future is taken from the reference before the mutable
        // field borrows exist, so a close requested while the action runs stops
        // the reader without cancelling the action.
        let close = self.close;
        let dispatch = handle_watching_peer(
            handling,
            PeerWatch {
                reader: &mut held,
                observation,
                pending_frame: pending,
            },
            close.drain_requested(),
        )
        .await;
        // A dispatch that ends the connection abandons any failure buffered
        // behind it, so the failure is reported here as the disconnect it is.
        settle_dispatch(dispatch, self.inbound, &self.recovery)
    }

    /// Run one action without polling the reader.
    ///
    /// A graceful close's terminal exchange must finish output it already
    /// admitted, so trailing input must not end the stream in the middle of it:
    /// a partial header followed by a write-half close would otherwise fail the
    /// live body and skip the queued-push drain. The caller's close deadline
    /// still bounds the handler and its writes.
    pub(super) async fn dispatch_terminal(
        &mut self,
        state: &mut LoopState<'_>,
        queued: QueuedBytes,
        action: ObservedAction<'_, F::Frame>,
    ) -> io::Result<Dispatch> {
        // An immediate close cancels the remaining work instead of running a
        // terminal exchange: the handler may have requested it through its
        // push handle while returning an ordinary response.
        if self.close.is_aborting() {
            state.streams.abort();
            return Ok(Dispatch::Stop);
        }
        let handles = DispatchHandles {
            assembly: &mut self.inbound.message_assembly,
            pipeline: &mut self.inbound.pipeline,
            sink: &mut *self.sink,
            actor: &mut *self.actor,
            queued,
            ctx: self.ctx,
            wait: self.wait,
            close: self.close,
        };
        let dispatch = run_action(action, state, handles).await;
        settle_dispatch(dispatch, self.inbound, &self.recovery)
    }
}

/// Run one reply-producing action against the connection's handles.
async fn run_action<S, E, K, F>(
    action: ObservedAction<'_, F::Frame>,
    state: &mut LoopState<'_>,
    mut handles: DispatchHandles<'_, S, E, K, F>,
) -> io::Result<Dispatch>
where
    S: Serializer + FrameMetadata<Frame = Envelope> + Send + Sync,
    E: Packet,
    K: Sink<F::Frame, Error = io::Error> + Unpin + Send,
    F: FrameCodec,
    Envelope: DecodeWith<S> + EncodeWith<S>,
{
    match action {
        ObservedAction::Frame(frame) => dispatch_frame(frame, state, handles).await,
        ObservedAction::Drain => drain_parked(state, &mut handles).await,
        ObservedAction::Handler(outcome) => {
            state
                .streams
                .finish_active(outcome, handles.reborrow())
                .await
        }
        ObservedAction::FailBody(reason) => {
            fail_body_ending_with(state, &mut handles, reason).await
        }
        ObservedAction::Expire(ids) => {
            let budget = ChunkBudget::measure(&handles, &state.parked);
            state.streams.expire(&ids, budget, handles.reborrow()).await
        }
    }
}
