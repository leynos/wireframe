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
    codec::FrameCodec,
    connection::{BoundedWrite, ConnectionActor, write_before_bound_with},
    hooks::ErasedProtocolError,
    metrics::PushWriteAbandonReason,
    serializer::Serializer,
};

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
    deadline: Option<Instant>,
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
        match stop_before_write(deadline, shutdown, started) {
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
        // The write re-checks the deadline after the protocol hook, so a hook
        // that returns past it discards the frame rather than sending it.
        let write = transport.write_before_close(frame, deadline);
        let bound =
            write_before_bound_with(write, shutdown, until_close(deadline, started)).await?;
        match bound {
            BoundedWrite::Finished(true) => {}
            BoundedWrite::Finished(false) | BoundedWrite::GraceExpired => {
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
