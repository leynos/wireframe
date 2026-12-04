//! Delivery of an expired inactivity deadline on a streaming connection.
//!
//! The loop checks the deadline at the top of every step rather than only in
//! its idle wait, so a connection kept busy by pushes or by frames that never
//! complete a message still reaches the expiry. Delivering it here, on the
//! connection's own task and between steps, is what lets the protocol's
//! callback write frames and close without racing a reply: no frame is
//! part-written when the callback runs.
//!
//! The work lives apart from [`super::stream_dispatch`] so that module stays
//! the state machine, while this one owns what an expiry does.

use std::{io, time::Duration};

use futures::{Sink, Stream};
use tokio::time::Instant;
use tracing::debug;

use super::{
    super::{
        envelope::{Envelope, Packet},
        recovery_codec::DecodedItem,
    },
    stream_dispatch::{Connection, Step},
    stream_handles::LoopState,
};
use crate::{
    codec::FrameCodec,
    connection::PendingPushes,
    frame::FrameMetadata,
    inactivity::{InactivityDecision, InactivityExpiry, InactivityHandle, InactivityTimer},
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
    /// Expire whatever has fallen due at the top of a step.
    ///
    /// Buffered state is expired first, so a body the read deadline evicted is
    /// failed before the inactivity deadline can close the connection under
    /// it.
    ///
    /// The inactivity deadline is judged against the clock as it stands once
    /// that work is done, not as it stood when the step began. Failing a body
    /// waits on its handler, and a deadline that passed during the wait would
    /// otherwise look unexpired: a frame buffered after it would be dispatched
    /// and re-arm a deadline that had already passed.
    ///
    /// Returns `true` when the connection must stop.
    pub(super) async fn expire_due(
        &mut self,
        state: &mut LoopState<'_>,
        queued: QueuedBytes,
    ) -> io::Result<bool> {
        if self.expire_bodies(state, queued.clone()).await? {
            return Ok(true);
        }
        self.expire_inactivity(state, queued, Instant::now()).await
    }

    /// Deliver the inactivity expiry if the deadline has passed.
    ///
    /// The protocol's callback runs first and its decision is applied to the
    /// deadline before any frame is written, so a slow write cannot deliver
    /// the same expiry twice. A connection that stays open writes the queued
    /// frames as one push batch, which keeps the peer observed exactly as any
    /// other push does. A closing connection writes them after the pushes it
    /// had already accepted, each bounded by the idle grace, so a peer that
    /// stopped reading cannot hold the close.
    ///
    /// Returns `true` when the connection must stop.
    async fn expire_inactivity(
        &mut self,
        state: &mut LoopState<'_>,
        queued: QueuedBytes,
        now: Instant,
    ) -> io::Result<bool> {
        let Some(timer) = self.inactivity.as_ref() else {
            return Ok(false);
        };
        // A frame read while the loop was busy is dispatched before the
        // deadline is judged, provided the peer sent it before the deadline
        // passed: activity must be counted first. A frame that arrived after
        // the deadline cannot rescue it.
        if buffered_before(
            self.inbound.pending.is_some(),
            self.inbound.pending_since,
            timer,
        ) {
            return Ok(false);
        }
        let Some(idle_for) = timer.expired_for(now) else {
            return Ok(false);
        };
        let mut expiry = InactivityExpiry::new(idle_for);
        let decision = self.inbound.pipeline.on_inactivity_expired(&mut expiry);
        apply_decision(timer.handle(), decision);
        report_expiry(decision, idle_for, self.actor.connection_id());
        let frames = expiry.into_frames();
        if decision == InactivityDecision::Close {
            // The frames the push queues already accepted are still owed to
            // the peer, and the protocol's own frames follow them.
            self.close_with_pushes(frames).await?;
            state.streams.abort();
            return Ok(true);
        }
        if frames.is_empty() {
            return Ok(false);
        }
        self.write_expiry_frames(state, frames, queued).await
    }

    /// Write the frames an expiry callback queued on a connection that stays open.
    ///
    /// Returns `true` when the write ended the connection.
    async fn write_expiry_frames(
        &mut self,
        state: &mut LoopState<'_>,
        frames: Vec<F::Frame>,
        queued: QueuedBytes,
    ) -> io::Result<bool> {
        match self
            .write_pushes(state, PendingPushes::mixed(frames), queued)
            .await?
        {
            Step::Continue => Ok(false),
            Step::Closed => Ok(true),
            Step::Failed(error) => Err(error),
        }
    }
}

/// Return whether a buffered frame arrived before the deadline passed.
///
/// A buffered frame with no recorded arrival is given the benefit of the
/// doubt, so an unknown never discards activity.
fn buffered_before(is_buffered: bool, read_at: Option<Instant>, timer: &InactivityTimer) -> bool {
    is_buffered && read_at.is_none_or(|instant| !timer.passed_by(instant))
}

/// Move the deadline to where the protocol's decision leaves it.
///
/// A closing connection is disarmed as well: the frames it still owes are
/// written after this, and the deadline must not be found due again while
/// they are.
fn apply_decision(handle: &InactivityHandle, decision: InactivityDecision) {
    match decision {
        InactivityDecision::Rearm => handle.touch(),
        InactivityDecision::Close | InactivityDecision::Disarm => handle.disarm(),
    }
}

/// Count one expiry and report it with its connection and decision.
fn report_expiry(
    decision: InactivityDecision,
    idle_for: Duration,
    connection_id: Option<crate::session::ConnectionId>,
) {
    crate::metrics::inactivity::inc_inactivity_expiry(decision);
    debug!(
        connection_id = ?connection_id,
        decision = decision.as_str(),
        idle_ms = u64::try_from(idle_for.as_millis()).unwrap_or(u64::MAX),
        "connection inactivity deadline expired"
    );
}
