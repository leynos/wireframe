//! Connection loop with a single streaming request-body dispatch slot.
//!
//! A connection delivers at most one streaming request body at a time. The
//! slot owns the handler future, the byte-accounted sender, and at most one
//! in-flight chunk admission. No task is detached: the loop polls the handler,
//! the admission future, and the inbound socket from one place, so cancelling
//! the connection cancels every part of the exchange.
//!
//! Completed buffered messages that arrive while a stream is live are parked
//! and dispatched in completion order once the slot frees. A message for a
//! streaming route that completed while the slot was busy is parked too and
//! later delivered as a pre-filled, single-chunk body stream.
//!
//! The loop drives the reader and writer halves of one framed transport. Each
//! action rebuilds its [`DispatchHandles`] bundle from disjoint borrows, so the
//! reader is never held while a reply is written, and the bundle is never held
//! while the next frame is awaited.
//!
//! This module owns the state machine — which event arrived, what it means, and
//! what to do next. The maintenance actions it schedules live in
//! [`super::stream_actions`]; the wait that produces an event lives in
//! [`super::stream_reads`], and writing a push batch lives in
//! [`super::stream_pushes`].

use std::{io, time::Duration};

use futures::{Sink, Stream};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

// Re-exported so the loop's callers keep naming these through the module that
// owns the state machine, while their definitions stay in `stream_types`.
pub(super) use super::stream_types::{AdmissionWait, DispatchContext, Event, Step};
use super::{
    super::{
        envelope::{Envelope, Packet},
        frame_handling::Dispatch,
        recovery_codec::DecodedItem,
    },
    frames::InboundFrames,
    recovery::{RecoveryCoordinator, report_pending_failure},
    stream_actions::finish_step,
    stream_diagnostics,
    stream_handles::{DispatchHandles, LoopState},
    stream_inactivity::Upkeep,
    stream_observed::ObservedAction,
    stream_types::STALLED_BODY_BOUND,
};
use crate::{
    close::{CloseControl, DrainSignal},
    codec::FrameCodec,
    connection::ConnectionActor,
    frame::FrameMetadata,
    hooks::ErasedProtocolError,
    inactivity::InactivityTimer,
    message::{DecodeWith, EncodeWith},
    request::QueuedBytes,
    serializer::Serializer,
};

#[cfg(test)]
#[path = "stream_watch_support.rs"]
mod watch_support;

#[cfg(test)]
#[path = "stream_admission_watch_tests.rs"]
mod admission_watch_tests;

#[cfg(test)]
#[path = "stream_watch_tests.rs"]
mod watch_tests;

#[cfg(test)]
#[path = "stream_reply_watch_tests.rs"]
mod reply_watch_tests;

#[cfg(test)]
#[path = "stream_close_request_tests.rs"]
mod close_request_tests;

#[cfg(test)]
#[path = "stream_push_preemption_tests.rs"]
mod push_preemption_tests;

// The parked gauge is process-wide, so its endings are driven in child
// processes of this test binary rather than inline beside the other scenarios.
#[cfg(all(test, feature = "metrics"))]
#[path = "stream_parked_gauge_tests.rs"]
mod parked_gauge_tests;

/// One connected transport and the immutable inputs that drive it.
pub(super) struct Connection<'a, S, E, R, K, F>
where
    S: Serializer + Send + Sync,
    E: Packet,
    R: Stream<Item = io::Result<DecodedItem<F::Frame>>> + Unpin,
    K: Sink<F::Frame, Error = io::Error> + Unpin + Send,
    F: FrameCodec,
{
    /// Read half of the framed transport.
    pub(super) reader: &'a mut R,
    /// Write half of the framed transport.
    pub(super) sink: &'a mut K,
    /// Inbound framing state, including the frame buffered while the previous
    /// one was handled.
    pub(super) inbound: &'a mut InboundFrames<DecodedItem<F::Frame>, F::Frame>,
    /// Actor that schedules and delivers every reply.
    pub(super) actor: &'a mut ConnectionActor<Envelope, ErasedProtocolError, F::Frame>,
    /// Immutable connection inputs.
    pub(super) ctx: &'a DispatchContext<'a, S, E, F>,
    /// Server shutdown signal; cancelling it stops this connection.
    pub(super) shutdown: &'a CancellationToken,
    /// Connection-wide token cancelled only by a clean peer EOF.
    pub(super) peer_eof: &'a CancellationToken,
    /// Close requests recorded for this connection.
    pub(super) close: &'a CloseControl,
    /// Server-wide drain signal; its deadline can precede this connection's.
    pub(super) drain: &'a DrainSignal,
    /// Recovery policy this connection applies to decoder failures.
    pub(super) recovery: RecoveryCoordinator<'a>,
    /// Maximum wait for a handler or a body send while teardown runs.
    pub(super) wait: Duration,
    /// This connection's inactivity deadline, when one is configured.
    pub(super) inactivity: Option<InactivityTimer>,
}

/// Read and process frames until the stream closes or an I/O error occurs.
///
/// The connection is taken by value: the loop owns the transport, the framing
/// state and the actor for the whole exchange, so there is nothing left for the
/// caller to use once it returns.
pub(super) async fn run<S, E, F, R, K>(
    mut connection: Connection<'_, S, E, R, K, F>,
) -> io::Result<()>
where
    S: Serializer + FrameMetadata<Frame = Envelope> + Send + Sync,
    E: Packet,
    F: FrameCodec,
    R: Stream<Item = io::Result<DecodedItem<F::Frame>>> + Unpin,
    K: Sink<F::Frame, Error = io::Error> + Unpin + Send,
    Envelope: DecodeWith<S> + EncodeWith<S>,
{
    let mut state = LoopState::new(QueuedBytes::new());
    state.streams.lend(connection.ctx.connection.clone());
    let outcome = loop {
        match connection.step(&mut state).await {
            Ok(Step::Continue) => {}
            Ok(Step::Closed) => break Ok(()),
            // A failed step and a failed connection both end the loop with
            // the error they carry.
            Ok(Step::Failed(error)) | Err(error) => break Err(error),
        }
    };
    // A failure still buffered when reading stops has no later read to apply
    // its policy, so it is reported as the disconnect the ending is.
    report_pending_failure(connection.inbound, &connection.recovery);
    // Dropping the loop state releases the parked-body gauge for whatever the
    // connection still holds.
    drop(state);
    outcome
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
    /// Advance the connection loop by one decision.
    async fn step(&mut self, state: &mut LoopState<'_>) -> io::Result<Step> {
        // Shutdown is observed here, not only at the read boundary. A pending
        // chunk admission and a parked reply both keep the loop off the reader,
        // so a cancelled token would otherwise never be seen while either one
        // retries, and the connection would outlive the server's drain.
        if self.shutdown.is_cancelled() {
            state.streams.abort();
            return Ok(Step::Closed);
        }
        // A graceful close is carried out here, between units of work: the
        // handler and reply of the previous step have finished, and nothing
        // new is read or dispatched once it has been requested.
        if self.is_closing() {
            return self.close_gracefully(state).await;
        }
        let queued = state.streams.queued();
        // The stall check reads the clock here: it decides whether the body
        // has already exceeded its bound.
        let now = Instant::now();
        if let Some(step) = self.settle_stalled_body(state, queued.clone(), now).await? {
            return Ok(step);
        }
        // Upkeep above awaits work that can outlast the admission stall bound.
        // Once the bound has passed, a drive would race a ready admission
        // against a zero-duration cap and could admit a chunk the stall check
        // is meant to refuse first. Return to the top so the check runs again
        // against the fresh reading before any retry.
        let drive_at = Instant::now();
        if state.streams.stall_expired_at(STALLED_BODY_BOUND, drive_at) {
            return Ok(Step::Continue);
        }
        let admission = self
            .drive_admission(state, queued.clone(), drive_at)
            .await?;
        if let Some(step) = self
            .settle_admission(state, admission, queued.clone())
            .await?
        {
            return Ok(step);
        }
        if state.streams.has_pending_send() {
            // A chunk still waiting for admission cannot be joined by another:
            // `push_chunk` refuses it, and the refusal is indistinguishable
            // from an abandoned body. Return to the top instead, where shutdown
            // is re-checked, expiry and the memory budget run again, and the
            // admission is driven against a freshly measured budget.
            return Ok(Step::Continue);
        }
        if let Some(step) = self
            .settle_upkeep(state, queued.clone(), Upkeep::Parked)
            .await?
        {
            return Ok(step);
        }
        let event = self.next_event(state).await;
        self.handle_event(state, event, queued).await
    }

    /// Build the action-scoped handle bundle from disjoint connection borrows.
    ///
    /// The bundle borrows the two mutable pieces of inbound framing rather
    /// than the whole value, so the reader and its buffered frame stay
    /// reachable for the duration of the action.
    pub(super) const fn handles(&mut self, queued: QueuedBytes) -> DispatchHandles<'_, S, E, K, F> {
        DispatchHandles {
            assembly: &mut self.inbound.message_assembly,
            pipeline: &mut self.inbound.pipeline,
            sink: &mut *self.sink,
            actor: &mut *self.actor,
            queued,
            ctx: self.ctx,
            wait: self.wait,
            close: self.close,
        }
    }

    /// Route one loop event to its handler.
    pub(super) async fn handle_event(
        &mut self,
        state: &mut LoopState<'_>,
        event: Event<F::Frame>,
        queued: QueuedBytes,
    ) -> io::Result<Step> {
        match event {
            Event::Shutdown => {
                state.streams.abort();
                Ok(Step::Closed)
            }
            Event::CloseRequested => self.close_gracefully(state).await,
            Event::Tick => {
                stream_diagnostics::read_timed_out();
                Ok(Step::Continue)
            }
            Event::Pushes(pushes) => self.write_pushes(state, pushes, queued).await,
            Event::LanesIdle | Event::InactivityDue => {
                // Every push handle has been dropped, so only the inbound read
                // can produce work; or the next step delivers a due expiry.
                Ok(Step::Continue)
            }
            Event::Handler(outcome) => {
                // Forwarding the reply writes to the transport, which can block
                // for as long as the peer declines to read, so the peer's read
                // half stays observed throughout.
                let dispatch = self
                    .dispatch_observed(state, queued, ObservedAction::Handler(outcome))
                    .await?;
                Ok(finish_step(dispatch))
            }
            Event::Frame(Ok(Some(frame))) => {
                let dispatch = self
                    .dispatch_observed(state, queued, ObservedAction::Frame(&frame))
                    .await?;
                Ok(finish_step(dispatch))
            }
            Event::Frame(Ok(None)) => self.handle_peer_eof(state, queued).await,
            Event::Frame(Err(error)) => {
                let reason = io::Error::new(
                    error.kind(),
                    "inbound frame decoding failed while a request body was open",
                );
                // The decode error ends the connection whatever the body's reply
                // did, so the delivery outcome cannot change the decision. The
                // reply is still forwarded through the observed path, because it
                // may stream for an unbounded time.
                self.dispatch_observed(state, queued, ObservedAction::FailBody(reason))
                    .await?;
                Ok(Step::Failed(error))
            }
        }
    }

    /// End the connection after the peer closed its write half.
    ///
    /// The peer may still be reading, so what the connection already owes is
    /// delivered first: the live body's reply, the messages parked behind it,
    /// and the pushes already queued.
    async fn handle_peer_eof(
        &mut self,
        state: &mut LoopState<'_>,
        queued: QueuedBytes,
    ) -> io::Result<Step> {
        // The read half ended, which is permanent for the connection.
        // Record it before the parked messages drain, so each of their
        // replies is bounded by the actor's peer-close grace instead of
        // waiting on a producer nobody can interrupt.
        self.peer_eof.cancel();
        // A body cut short by the peer's EOF cannot complete, so it
        // fails with the same reason a truncated upload reports.
        let reason = io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "connection closed before the request body completed",
        );
        // A reply cancelled while it was being written leaves a partial
        // frame behind, so parked messages must not be served on that
        // connection: each would be read as part of the broken stream.
        if self
            .dispatch_observed(state, queued.clone(), ObservedAction::FailBody(reason))
            .await?
            == Dispatch::Stop
        {
            return Ok(Step::Closed);
        }
        // The read half has ended, so the loop closes however the drain
        // finished; its outcome only decides whether the writes below it
        // were still permitted.
        let dispatch = self
            .dispatch_observed(state, queued, ObservedAction::Drain)
            .await?;
        if dispatch == Dispatch::Stop {
            // A reply abandoned mid-frame leaves a partial frame on the
            // wire, so queued pushes must not be written after it.
            return Ok(Step::Closed);
        }
        // Frames already queued are still delivered; anything pushed
        // afterwards is rejected because the actor closes both lanes. Only a
        // drain that wrote every frame is a completed flush; a shutdown that
        // abandoned some must keep the close's outcome conservative.
        if self.drain_pushes().await? {
            self.close.record_flushed();
        }
        Ok(Step::Closed)
    }
}
