//! Writing the push output a graceful close accepted.
//!
//! The connection seals its push lanes when it starts closing and writes only
//! the frames they already hold. Each write is bounded by the earliest close
//! deadline and by the server's stop token, and a frame discarded at that
//! boundary is reported as close output rather than as a transport error.

use std::io;

use futures::Sink;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::{
    close_discards::{CloseDiscard, DiscardReport, record_close_discards},
    preemption::{WriteStop, stop_before_write},
    push_service::PushTransport,
};
use crate::{
    app::{Envelope, PushWriteDiagnostics},
    close::{CloseControl, DrainSignal},
    codec::FrameCodec,
    connection::{BoundedWrite, ConnectionActor, write_before_bound_with},
    hooks::ErasedProtocolError,
    metrics::PushWriteAbandonReason,
    serializer::Serializer,
};

/// The effective close deadline, read from the connection and the server.
///
/// A server drain can arrive after a connection already holds a later
/// deadline, or while a `before_send` hook is running, so the boundary asks
/// this type for the instant at the moment it checks rather than trusting a
/// snapshot taken when the batch started.
#[derive(Clone, Copy)]
pub(super) struct CloseDeadline<'a> {
    /// The connection's own graceful deadline.
    close: &'a CloseControl,
    /// Server-wide drain signal, whose deadline can be earlier.
    drain: &'a DrainSignal,
}

impl<'a> CloseDeadline<'a> {
    /// Read the two deadline sources.
    pub(super) const fn new(close: &'a CloseControl, drain: &'a DrainSignal) -> Self {
        Self { close, drain }
    }

    /// The earlier deadline in force right now, if either source has one.
    pub(super) fn instant(&self) -> Option<Instant> {
        earlier_deadline(self.close.drain_deadline(), self.drain.deadline())
    }

    /// Whether an immediate close has been requested since the batch began.
    ///
    /// An abort has no deadline, so the deadline checks would let a ready
    /// sink take the remaining frames; it must stop the drain explicitly.
    pub(super) fn aborting(&self) -> bool { self.close.is_aborting() }
}

/// Choose the earliest of two deadlines, ignoring an absent one.
///
/// A server drain can be earlier than the deadline a connection already
/// holds, and the boundary samples the effective deadline either side of its
/// clock read, so the earlier of any pair bounds the accepted output.
pub(super) fn earlier_deadline(
    connection: Option<Instant>,
    server: Option<Instant>,
) -> Option<Instant> {
    match (connection, server) {
        (Some(conn), Some(drain)) => Some(conn.min(drain)),
        (Some(conn), None) => Some(conn),
        (None, Some(drain)) => Some(drain),
        (None, None) => None,
    }
}

/// Seal the push lanes and write the frames they already hold.
///
/// Returns whether every frame reached the transport. A server stop abandons a
/// write that would block, exactly as it does for any other push, and the
/// frames behind it are dropped.
///
/// Unlike the drain that follows a peer's half-close, no idle grace applies:
/// the caller asked for this close and gave it a deadline, so that deadline —
/// enforced by `run_until_preempted` — is the bound, and a slow but reading
/// peer keeps the whole of it.
pub(super) async fn write_accepted_pushes<S, K, F>(
    transport: &mut PushTransport<'_, S, K, F>,
    actor: &mut ConnectionActor<Envelope, ErasedProtocolError, F::Frame>,
    shutdown: &CancellationToken,
    deadline: CloseDeadline<'_>,
) -> io::Result<bool>
where
    S: Serializer + Send + Sync,
    K: Sink<F::Frame, Error = io::Error> + Unpin + Send,
    F: FrameCodec,
{
    let pending = actor.take_pending_pushes();
    let diagnostics = transport.diagnostics.with_priority(pending.priority);
    let mut remaining = pending.frames.len();
    for frame in pending.frames {
        let written = write_drain_frame::<S, K, F>(DrainFrame {
            transport,
            actor,
            shutdown,
            deadline,
            diagnostics,
            frame,
            remaining,
        })
        .await?;
        if written == DrainStep::Stopped {
            return Ok(false);
        }
        remaining = remaining.saturating_sub(1);
    }
    Ok(true)
}

/// Whether the close drain may write another frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DrainStep {
    /// The frame reached the transport.
    Written,
    /// A bound discarded this and the remaining frames.
    Stopped,
}

/// One accepted frame the close drain is writing.
struct DrainFrame<'a, 'b, 'c, S, K, F>
where
    S: Serializer + Send + Sync,
    K: Sink<F::Frame, Error = io::Error> + Unpin + Send,
    F: FrameCodec,
{
    /// Transport the frame is written through.
    transport: &'a mut PushTransport<'b, S, K, F>,
    /// Actor whose accepted frames are counted and reported.
    actor: &'a mut ConnectionActor<Envelope, ErasedProtocolError, F::Frame>,
    /// Server stop token, which abandons a blocked write.
    shutdown: &'a CancellationToken,
    /// The close's effective deadline.
    deadline: CloseDeadline<'c>,
    /// Identity attached to abandonment reports.
    diagnostics: PushWriteDiagnostics,
    /// Frame to write.
    frame: F::Frame,
    /// Frames the batch still owed, including this one.
    remaining: usize,
}

/// The inputs one frame's boundary checks need.
struct BoundaryCheck<'a, F: FrameCodec> {
    /// The close's effective deadline and abort state.
    deadline: CloseDeadline<'a>,
    /// Server stop token, which takes precedence over the deadline.
    shutdown: &'a CancellationToken,
    /// Identity attached to the discard report.
    diagnostics: PushWriteDiagnostics,
    /// Actor whose accepted frames are reported. Held mutably so the
    /// connection future stays `Send`: a shared reference would require the
    /// actor to be `Sync`.
    actor: &'a mut ConnectionActor<Envelope, ErasedProtocolError, F::Frame>,
    /// When the frame's write began.
    started: Instant,
    /// Frames the batch still owed, including this one.
    remaining: usize,
}

impl<F: FrameCodec> BoundaryCheck<'_, F> {
    /// Report this frame's write discarded for `cause`.
    fn record(&mut self, cause: CloseDiscard) {
        record_close_discards(&DiscardReport::<F> {
            diagnostics: self.diagnostics,
            actor: &*self.actor,
            started: self.started,
            remaining: self.remaining,
            cause,
        });
    }

    /// Report the frames dropped at the post-hook boundary.
    ///
    /// A stop that fires together with the deadline keeps its own
    /// attribution, exactly as it does before the write starts.
    fn record_boundary_discard(&mut self) {
        if self.shutdown.is_cancelled() {
            self.diagnostics
                .record_abandonment(PushWriteAbandonReason::Shutdown, self.started.elapsed());
        } else {
            self.record(CloseDiscard::Deadline);
        }
    }
}

/// What the post-hook boundary decided for one prepared frame.
enum BoundaryDecision {
    /// The frame may be written under these bounds.
    Send {
        /// The effective deadline after the hook.
        deadline: Option<Instant>,
        /// The boundary instant the decision used.
        now: Instant,
    },
    /// The frame was discarded and reported.
    Discard,
}

/// Check the abort and pre-write bounds before a frame is prepared.
///
/// Returns false when the frame, and every frame behind it, must be reported
/// and abandoned.
fn check_before_write<F>(check: &mut BoundaryCheck<'_, F>) -> bool
where
    F: FrameCodec,
{
    // An abort accepted before this frame ends the drain at once: it has no
    // deadline, so the deadline checks alone would let a ready sink take the
    // remaining frames.
    if check.deadline.aborting() {
        check.record(CloseDiscard::Immediate);
        return false;
    }
    // The deadline is checked before each write: once it has passed, no
    // further frame may go on the wire, even if the transport would take it
    // immediately. A shutdown that fires together with the deadline keeps its
    // own attribution.
    match stop_before_write(check.deadline.instant(), check.shutdown, check.started) {
        Some(WriteStop::Shutdown) => {
            check
                .diagnostics
                .record_abandonment(PushWriteAbandonReason::Shutdown, check.started.elapsed());
            false
        }
        Some(WriteStop::Deadline) => {
            check.record(CloseDiscard::Deadline);
            false
        }
        None => true,
    }
}

/// Re-read the close bounds after the protocol hook.
///
/// The hook may request a server drain or an immediate close, so an abort and
/// the deadline are both checked here. The deadline is read on both sides of
/// the check so a request that lands between the reads is still seen, and the
/// boundary is sampled after the final read: a zero-duration drain recorded
/// between the reads then compares as already expired, rather than as later
/// than the clock that judges it. Sampling the boundary first would let the
/// biased write race reach a ready sink after that deadline.
fn check_post_hook<F>(check: &mut BoundaryCheck<'_, F>) -> BoundaryDecision
where
    F: FrameCodec,
{
    if check.deadline.aborting() {
        check.record(CloseDiscard::Immediate);
        return BoundaryDecision::Discard;
    }
    let at_before = check.deadline.instant();
    let at = earlier_deadline(at_before, check.deadline.instant());
    let boundary = Instant::now();
    if check.deadline.aborting() {
        check.record(CloseDiscard::Immediate);
        return BoundaryDecision::Discard;
    }
    if is_expired(at, boundary) {
        check.record_boundary_discard();
        return BoundaryDecision::Discard;
    }
    BoundaryDecision::Send {
        deadline: at,
        now: boundary,
    }
}

/// Whether a deadline read before `boundary` has already expired.
///
/// `boundary` must be sampled after the final deadline read. A zero-duration
/// drain recorded between the reads then carries a deadline the boundary
/// already meets, so a ready sink cannot take the frame after it.
fn is_expired(deadline: Option<Instant>, boundary: Instant) -> bool {
    deadline.is_some_and(|at| boundary >= at)
}

/// Write one accepted frame under the close's bounds.
async fn write_drain_frame<S, K, F>(input: DrainFrame<'_, '_, '_, S, K, F>) -> io::Result<DrainStep>
where
    S: Serializer + Send + Sync,
    K: Sink<F::Frame, Error = io::Error> + Unpin + Send,
    F: FrameCodec,
{
    let DrainFrame {
        transport,
        actor,
        shutdown,
        deadline,
        diagnostics,
        frame,
        remaining,
    } = input;
    let started = Instant::now();
    let mut check = BoundaryCheck::<F> {
        deadline,
        shutdown,
        diagnostics,
        actor: &mut *actor,
        started,
        remaining,
    };
    if !check_before_write(&mut check) {
        return Ok(DrainStep::Stopped);
    }
    let mut prepared = frame;
    transport.prepare_push(&mut prepared);
    let (at, boundary) = match check_post_hook(&mut check) {
        BoundaryDecision::Send {
            deadline: at,
            now: boundary,
        } => (at, boundary),
        BoundaryDecision::Discard => return Ok(DrainStep::Stopped),
    };
    let write = transport.write_prepared(prepared);
    let bound = write_before_bound_with(write, shutdown, until_close(at, boundary)).await?;
    match bound {
        BoundedWrite::Finished(()) => {}
        BoundedWrite::GraceExpired => {
            check.record(CloseDiscard::Deadline);
            return Ok(DrainStep::Stopped);
        }
        BoundedWrite::Stopped => {
            diagnostics.record_abandonment(PushWriteAbandonReason::Shutdown, started.elapsed());
            return Ok(DrainStep::Stopped);
        }
    }
    actor.record_frame_written();
    Ok(DrainStep::Written)
}

/// Complete when the close deadline passes, or never when there is none.
async fn until_close(deadline: Option<Instant>, now: Instant) {
    match deadline {
        Some(at) => {
            // A deadline that had already passed at `now` must abandon the
            // write on this poll rather than after a timer tick, so a
            // preempting close cannot drop the loop before the frames are
            // reported.
            if at > now {
                tokio::time::sleep_until(at).await;
            }
        }
        None => std::future::pending().await,
    }
}

#[cfg(test)]
#[path = "close_drain_tests.rs"]
mod tests;
