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
        let started = Instant::now();
        // The deadline is checked before each write: once it has passed, no
        // further frame may go on the wire, even if the transport would take
        // it immediately. A shutdown that fires together with the deadline
        // keeps its own attribution.
        match stop_before_write(deadline.instant(), shutdown, started) {
            Some(WriteStop::Shutdown) => {
                diagnostics.record_abandonment(PushWriteAbandonReason::Shutdown, started.elapsed());
                return Ok(false);
            }
            Some(WriteStop::Deadline) => {
                record_deadline_discards::<F>(diagnostics, actor, started, remaining);
                return Ok(false);
            }
            None => {}
        }
        // The protocol hook runs before the transport send, and a server drain
        // can be requested while it runs. Re-read the effective deadline and
        // the clock immediately after it, so a frame prepared past a deadline
        // that did not exist when the batch started is still discarded.
        let mut prepared = frame;
        transport.prepare_push(&mut prepared);
        // A drain requested between the deadline read and the clock read
        // would make the deadline appear later than the captured clock, so
        // both sides of the clock are sampled and the earlier deadline wins.
        let at_before = deadline.instant();
        let boundary = Instant::now();
        let at = earlier_deadline(at_before, deadline.instant());
        if at.is_some_and(|deadline_at| boundary >= deadline_at) {
            discard_at_boundary(&BoundaryDiscard::<F> {
                diagnostics,
                actor,
                shutdown,
                started,
                remaining,
            });
            return Ok(false);
        }
        let write = transport.write_prepared(prepared);
        let bound = write_before_bound_with(write, shutdown, until_close(at, boundary)).await?;
        match bound {
            BoundedWrite::Finished(()) => {}
            BoundedWrite::GraceExpired => {
                record_deadline_discards::<F>(diagnostics, actor, started, remaining);
                return Ok(false);
            }
            BoundedWrite::Stopped => {
                diagnostics.record_abandonment(PushWriteAbandonReason::Shutdown, started.elapsed());
                return Ok(false);
            }
        }
        actor.record_frame_written();
        remaining = remaining.saturating_sub(1);
    }
    Ok(true)
}

/// One frame the post-hook boundary discarded.
struct BoundaryDiscard<'a, F: FrameCodec> {
    /// Identity attached to the abandonment report.
    diagnostics: PushWriteDiagnostics,
    /// Actor whose accepted frames are counted.
    actor: &'a ConnectionActor<Envelope, ErasedProtocolError, F::Frame>,
    /// Server stop token, which takes precedence over the deadline.
    shutdown: &'a CancellationToken,
    /// When the frame's write began.
    started: Instant,
    /// Frames the batch still owed, including this one.
    remaining: usize,
}

/// Report the frame the post-hook boundary discarded, with its cause.
///
/// A stop that fires together with the deadline keeps its own attribution,
/// exactly as it does before the write starts.
fn discard_at_boundary<F>(discard: &BoundaryDiscard<'_, F>)
where
    F: FrameCodec,
{
    let BoundaryDiscard {
        diagnostics,
        actor,
        shutdown,
        started,
        remaining,
    } = *discard;
    if shutdown.is_cancelled() {
        diagnostics.record_abandonment(PushWriteAbandonReason::Shutdown, started.elapsed());
    } else {
        record_deadline_discards::<F>(diagnostics, actor, started, remaining);
    }
}

/// Report the frames a close deadline discarded and count them once.
fn record_deadline_discards<F>(
    diagnostics: PushWriteDiagnostics,
    actor: &ConnectionActor<Envelope, ErasedProtocolError, F::Frame>,
    started: Instant,
    remaining: usize,
) where
    F: FrameCodec,
{
    let discarded = actor.take_undelivered_count().max(remaining);
    if discarded > 0 {
        diagnostics.record_close_deadline(started.elapsed(), discarded);
    }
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
