//! Per-step maintenance actions for the streaming connection loop.
//!
//! [`super::stream_dispatch`] decides *when* each action runs; this module
//! holds the actions themselves. They are separate because each answers a
//! different question — has an assembly expired, is the connection over
//! budget, is a parked message now servable, how does the connection end — and
//! a loop that carried both the state machine and every action in one module
//! grew past the repository's module limit.
//!
//! Every action borrows the same [`DispatchHandles`] bundle, so a reply
//! produced by any of them travels the identical pipeline.

use std::{io, time::Duration};

use bytes::Bytes;
use futures::{Sink, Stream};

use super::{
    super::{
        envelope::{Envelope, Packet},
        frame_handling::{self, Dispatch, MemoryPressureAction},
        recovery_codec::DecodedItem,
    },
    stream_active::PendingEvent,
    stream_dispatch::{AdmissionWait, Connection, Step},
    stream_handles::{ChunkBudget, DispatchHandles, LoopState},
    stream_inactivity::Upkeep,
    stream_observed::ObservedAction,
    stream_parked::{dispatch_parked, parked_bytes},
};
use crate::{
    codec::FrameCodec,
    frame::FrameMetadata,
    message::{DecodeWith, EncodeWith},
    message_assembler::StreamingAssemblyId,
    request::QueuedBytes,
    serializer::Serializer,
};

/// Translate a response outcome into the loop's next decision.
pub(super) const fn finish_step(dispatch: Dispatch) -> Step {
    match dispatch {
        Dispatch::Continue => Step::Continue,
        Dispatch::Stop => Step::Closed,
    }
}

/// What one drive of the pending chunk admission decided.
pub(super) enum AdmissionStep {
    /// The admission settled, or stayed queued with the slot still live.
    ///
    /// An expired wait belongs here too: the slot records how long the chunk
    /// has been unadmitted, and the loop consults that record before the next
    /// drive, so resuming never loses the stall.
    Continue,
    /// The handler resolved first, so its reply is now owed.
    Handler(Option<Bytes>),
}

/// Advance the in-flight chunk admission, or report the handler if it resolves
/// first.
///
/// A handler that resolves here still owes a reply, and that reply may stream
/// for an unbounded time. The outcome is handed back rather than forwarded in
/// this scope because only the caller owns the reader, and is therefore the
/// only place that can forward the reply while still observing the peer.
pub(super) async fn drive_pending_admission(
    state: &mut LoopState<'_>,
    wait: Duration,
    budget: ChunkBudget,
) -> AdmissionStep {
    #[cfg(feature = "test-support")]
    observe_retained(state, budget);
    match state.streams.drive_pending(wait, budget).await {
        PendingEvent::Send(result) => state.streams.complete_send(result),
        PendingEvent::Handler(outcome) => return AdmissionStep::Handler(outcome),
        // The wait ended with the chunk still queued. The slot has recorded
        // the stall, so the caller only has to keep looping; the loop's own
        // bound is what ends a body the handler never reads.
        PendingEvent::Idle => return AdmissionStep::Continue,
    }
    AdmissionStep::Continue
}

/// Report the bytes this connection retains while a chunk waits for admission.
///
/// Only a socket-level scenario needs the total, and only test builds compile
/// the observation, so the production path stays free of it.
#[cfg(feature = "test-support")]
fn observe_retained(state: &LoopState<'_>, budget: ChunkBudget) {
    let streams = &state.streams;
    let retained = streams
        .retained_bytes()
        .saturating_add(budget.other_retained)
        .saturating_add(streams.pending_chunk_len());
    crate::test_helpers::retained_bytes::record(budget.limit, retained);
}

/// Purge expired assemblies and report the streaming bodies that must fail.
///
/// The reply an expired body produces is written by the caller through the
/// peer-observed path: it may stream for an unbounded time, so writing it here
/// would hide a peer that has already gone away.
pub(super) fn expire_finished_assemblies<S, E, K, F>(
    handles: &mut DispatchHandles<'_, S, E, K, F>,
) -> Vec<StreamingAssemblyId>
where
    S: Serializer + Send + Sync,
    E: Packet,
    F: FrameCodec,
    K: Sink<F::Frame, Error = io::Error> + Unpin + Send,
{
    let purged = frame_handling::purge_expired_assemblies(handles.assembly);
    handles.pipeline.purge_expired();
    purged.streaming().to_vec()
}

/// Abort the connection when retained bytes exceed the hard cap.
pub(super) async fn apply_memory_pressure<S, E, K, F>(
    state: &mut LoopState<'_>,
    handles: &mut DispatchHandles<'_, S, E, K, F>,
) -> io::Result<()>
where
    S: Serializer + Send + Sync,
    E: Packet,
    F: FrameCodec,
    K: Sink<F::Frame, Error = io::Error> + Unpin + Send,
{
    let pressure = frame_handling::evaluate_memory_pressure_with_retained(
        handles.assembly.as_ref(),
        Some(handles.ctx.effective_budgets),
        handles.pipeline.fragmentation_buffered_bytes(),
        state
            .streams
            .retained_bytes()
            .saturating_add(parked_bytes(&state.parked)),
    );
    if matches!(pressure, MemoryPressureAction::Abort) {
        state.streams.abort();
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "per-connection memory budget hard cap exceeded",
        ));
    }
    frame_handling::apply_memory_pressure(pressure, || {}).await
}

/// Dispatch every parked message while the slot is free.
pub(super) async fn drain_parked<S, E, K, F>(
    state: &mut LoopState<'_>,
    handles: &mut DispatchHandles<'_, S, E, K, F>,
) -> io::Result<Dispatch>
where
    S: Serializer + Send + Sync,
    E: Packet,
    F: FrameCodec,
    K: Sink<F::Frame, Error = io::Error> + Unpin + Send,
    Envelope: EncodeWith<S>,
{
    let mut dispatch = Dispatch::Continue;
    // A requested close — by an earlier reply or from outside — ends dispatch:
    // the messages still parked were never started. It is checked before each
    // message is taken, so a close recorded before the drain starts none.
    while dispatch == Dispatch::Continue && !handles.actor.is_closing() {
        let Some(message) = state.pop_parked() else {
            break;
        };
        // The messages still queued behind this one keep their bytes reserved
        // while it is answered.
        dispatch = dispatch_parked(message, &state.parked, handles.reborrow()).await?;
    }
    Ok(dispatch)
}

/// Fail the live body and report whether the connection may still write.
///
/// Closing the body also forwards any reply the handler managed to produce, so
/// the result carries that delivery's outcome. A cancelled reply can leave a
/// partial frame on the wire, and [`Dispatch::Stop`] says no later write may
/// follow it; the caller must not serve anything else on that connection.
pub(super) async fn fail_body_ending_with<S, E, K, F>(
    state: &mut LoopState<'_>,
    handles: &mut DispatchHandles<'_, S, E, K, F>,
    reason: io::Error,
) -> io::Result<Dispatch>
where
    S: Serializer + Send + Sync,
    E: Packet,
    F: FrameCodec,
    K: Sink<F::Frame, Error = io::Error> + Unpin + Send,
    Envelope: EncodeWith<S>,
{
    let budget = ChunkBudget::measure(handles, &state.parked);
    state
        .streams
        .close_active(Some(reason), budget, handles.reborrow())
        .await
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
    /// Fail a stalled body, then settle the upkeep its failure makes due.
    ///
    /// The failure awaits the body's handler and reply, so the deadline can
    /// pass there. Judging it immediately afterwards keeps a later handler
    /// from re-arming a deadline that had already expired.
    pub(super) async fn settle_stalled_body(
        &mut self,
        state: &mut LoopState<'_>,
        queued: QueuedBytes,
        now: tokio::time::Instant,
    ) -> io::Result<Option<Step>> {
        if self.fail_stalled_body(state, queued.clone(), now).await? {
            return Ok(Some(Step::Closed));
        }
        self.settle_upkeep(state, queued, Upkeep::Bodies).await
    }

    /// Run one piece of upkeep, then a requested close before the deadline.
    ///
    /// The work just awaited can record a close. A close already requested wins
    /// at the same boundary, so the deadline is left to the next step, which
    /// carries the close out first.
    pub(super) async fn settle_upkeep(
        &mut self,
        state: &mut LoopState<'_>,
        queued: QueuedBytes,
        upkeep: Upkeep,
    ) -> io::Result<Option<Step>> {
        if self.upkeep(state, queued, upkeep).await? {
            return Ok(Some(Step::Closed));
        }
        Ok(self.is_closing().then_some(Step::Continue))
    }

    /// Settle the outcome of driving the admission wait.
    pub(super) async fn settle_admission(
        &mut self,
        state: &mut LoopState<'_>,
        admission: AdmissionWait<F::Frame>,
        queued: QueuedBytes,
    ) -> io::Result<Option<Step>> {
        match admission {
            AdmissionWait::Handler(outcome) => {
                let dispatch = self
                    .dispatch_observed(state, queued, ObservedAction::Handler(outcome))
                    .await?;
                Ok(Some(finish_step(dispatch)))
            }
            AdmissionWait::Peer(event) => Ok(Some(self.handle_event(state, event, queued).await?)),
            AdmissionWait::Continue => Ok(None),
        }
    }
}
