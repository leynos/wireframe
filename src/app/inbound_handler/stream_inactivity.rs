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
    inactivity::{InactivityDecision, InactivityExpiry, InactivityHandle},
    message::{DecodeWith, EncodeWith},
    request::QueuedBytes,
    serializer::Serializer,
};

/// Step upkeep that is followed by a judgement of the inactivity deadline.
#[derive(Clone, Copy, Debug)]
pub(super) enum Upkeep {
    /// Apply the memory budget and fail bodies whose assembly expired.
    Bodies,
    /// Dispatch parked messages once the live slot is free.
    Parked,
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
    /// Run one piece of step upkeep, then judge the inactivity deadline.
    ///
    /// Both kinds of upkeep await work that can cross the deadline: failing a
    /// body waits on its handler, and a parked message's handler runs to
    /// completion. A frame read meanwhile is buffered. Judging the deadline
    /// straight afterwards, before the loop moves on, is what stops that frame
    /// from being dispatched and re-arming a deadline that had already passed;
    /// it is still dispatched first when the peer sent it before the deadline.
    ///
    /// Buffered state is expired before the deadline is judged, so a body the
    /// read deadline evicted is failed before the connection can be closed
    /// under it.
    ///
    /// Returns `true` when the connection must stop.
    pub(super) async fn upkeep(
        &mut self,
        state: &mut LoopState<'_>,
        queued: QueuedBytes,
        upkeep: Upkeep,
    ) -> io::Result<bool> {
        let must_stop = match upkeep {
            Upkeep::Bodies => self.expire_bodies(state, queued.clone()).await?,
            Upkeep::Parked => self.drain_parked(state, queued.clone()).await?,
        };
        if must_stop {
            return Ok(true);
        }
        // The work just awaited can record a close. A close already requested
        // wins at the same boundary, so the deadline is left to the next step,
        // which carries the close out first.
        if self.is_closing() {
            return Ok(false);
        }
        self.expire_inactivity(state, queued).await
    }

    /// Deliver the inactivity expiry if the deadline has passed.
    ///
    /// The clock is read here, at the moment of judgement, rather than taken
    /// from the step: every caller has just awaited work that may have crossed
    /// the deadline.
    ///
    /// The protocol's callback runs first and its decision is applied to the
    /// deadline before any frame is written, so a slow write cannot deliver
    /// the same expiry twice. A connection that stays open writes the queued
    /// frames as one push batch, which keeps the peer observed exactly as any
    /// other push does. A closing connection writes them after the pushes it
    /// had already accepted, each bounded by the idle grace, so a peer that
    /// stopped reading cannot hold the close.
    ///
    /// A decision that leaves the connection open and has frames to write
    /// awaits that write, and the write can outlast the period it has just
    /// re-armed. The deadline is therefore judged again after every such
    /// write, so this returns only once it has been judged with nothing
    /// awaited since. Each further pass is a real expiry — the period elapsed
    /// during the write — so the loop cannot spin.
    ///
    /// Returns `true` when the connection must stop.
    async fn expire_inactivity(
        &mut self,
        state: &mut LoopState<'_>,
        queued: QueuedBytes,
    ) -> io::Result<bool> {
        loop {
            match self.deliver_expiry(state, queued.clone()).await? {
                Delivery::Settled => return Ok(false),
                Delivery::Closed => return Ok(true),
                // A stop that arrived during the write ends the connection
                // here: going round again would run the protocol's callback
                // for a connection the server has already stopped.
                Delivery::Wrote if self.shutdown.is_cancelled() => {
                    state.streams.abort();
                    return Ok(true);
                }
                Delivery::Wrote => {}
            }
        }
    }

    /// Judge the deadline once and act on an expiry.
    async fn deliver_expiry(
        &mut self,
        state: &mut LoopState<'_>,
        queued: QueuedBytes,
    ) -> io::Result<Delivery> {
        let Some(timer) = self.inactivity.as_ref() else {
            return Ok(Delivery::Settled);
        };
        // One reading of the deadline answers both questions below. A handle
        // on another task can move it between two readings, and a frame
        // judged late against the old deadline would then be dropped by a
        // close that the new deadline no longer justifies.
        let Some(deadline) = timer.deadline() else {
            return Ok(Delivery::Settled);
        };
        // A frame read while the loop was busy is dispatched before the
        // deadline is judged, provided the connection read it before the
        // deadline passed: any activity it carries must be counted first. A
        // frame read after the deadline cannot rescue it.
        if self
            .inbound
            .pending
            .as_ref()
            .is_some_and(|buffered| read_before(buffered.read_at, deadline))
        {
            return Ok(Delivery::Settled);
        }
        let Some(idle_for) = timer.idle_at(deadline, Instant::now()) else {
            return Ok(Delivery::Settled);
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
            return Ok(Delivery::Closed);
        }
        if frames.is_empty() {
            return Ok(Delivery::Settled);
        }
        self.write_expiry_frames(state, frames, queued).await
    }

    /// Write the frames an expiry callback queued on a connection that stays open.
    async fn write_expiry_frames(
        &mut self,
        state: &mut LoopState<'_>,
        frames: Vec<F::Frame>,
        queued: QueuedBytes,
    ) -> io::Result<Delivery> {
        match self
            .write_pushes(state, PendingPushes::mixed(frames), queued)
            .await?
        {
            Step::Continue => Ok(Delivery::Wrote),
            Step::Closed => Ok(Delivery::Closed),
            Step::Failed(error) => Err(error),
        }
    }
}

/// What one judgement of the inactivity deadline left to do.
enum Delivery {
    /// The deadline has been judged and nothing was awaited afterwards.
    Settled,
    /// The connection must stop.
    Closed,
    /// An expiry's frames were written, so the deadline must be judged again.
    Wrote,
}

/// Return whether a buffered frame was read before `deadline` passed.
fn read_before(read_at: Instant, deadline: Instant) -> bool { read_at < deadline }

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
