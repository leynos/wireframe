//! Waiting out a recovery quarantine pause.
//!
//! A pause deliberately stops frame processing, but it must not extend the
//! life of an assembly whose expiry falls inside it. The wait therefore wakes
//! at the earlier of the pause end and the next assembly deadline, purging
//! expired assemblies as they come due.

use std::time::Duration;

use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::{
    app::frame_handling::purge_expired_assemblies,
    message_assembler::{MessageAssemblyState, StreamingAssemblyId},
};

/// Wait out a quarantine pause, or stop waiting when the connection shuts down.
///
/// The pause still runs to its own end; each assembly deadline inside it is an
/// additional wake-up that purges the expired state, so a partial message does
/// not keep its bytes and concurrent-assembly slot for the whole pause.
pub(super) async fn await_quarantine(
    duration: Duration,
    shutdown: &CancellationToken,
    message_assembly: &mut Option<MessageAssemblyState>,
    evicted_streams: &mut Vec<StreamingAssemblyId>,
) {
    // An unrepresentable pause deadline is treated as no deadline: the pause
    // then ends only on shutdown, after purging any assemblies that expire
    // while it waits. Saturating the instant would invent a cap the public
    // API does not define.
    let deadline = Instant::now().checked_add(duration);
    loop {
        let Some(wait) = next_wait(deadline, message_assembly.as_ref(), Instant::now()) else {
            // Only shutdown can end a pause with no deadline and no live
            // assembly.
            shutdown.cancelled().await;
            return;
        };
        tokio::select! {
            biased;
            () = shutdown.cancelled() => return,
            () = tokio::time::sleep(wait) => {}
        }
        if deadline.is_some_and(|at| Instant::now() >= at) {
            return;
        }
        if !purge_due(message_assembly, evicted_streams) {
            // The converted deadline was already past without the state
            // agreeing it was due, which a paused timer clock can report.
            // Wait out the rest of the original pause rather than spin.
            wait_out_pause(deadline, shutdown).await;
            return;
        }
    }
}

/// Duration until the next pause wake-up, or `None` when only shutdown can wake.
///
/// The wait ends at the earlier of the pause deadline and the next assembly
/// expiry, so an assembly inside the pause is purged when it becomes due.
fn next_wait(
    deadline: Option<Instant>,
    message_assembly: Option<&MessageAssemblyState>,
    now: Instant,
) -> Option<Duration> {
    let pause_wait = deadline.map(|at| at.saturating_duration_since(now));
    let expiry_wait = message_assembly
        .and_then(MessageAssemblyState::next_expiry)
        .map(Instant::from_std)
        .map(|at| at.saturating_duration_since(now));
    match (pause_wait, expiry_wait) {
        (Some(pause), Some(expiry)) => Some(pause.min(expiry)),
        (Some(pause), None) => Some(pause),
        (None, Some(expiry)) => Some(expiry),
        (None, None) => None,
    }
}

/// Purge expired assemblies, reporting whether any were evicted.
fn purge_due(
    message_assembly: &mut Option<MessageAssemblyState>,
    evicted_streams: &mut Vec<StreamingAssemblyId>,
) -> bool {
    let purged = purge_expired_assemblies(message_assembly);
    let evicted = !purged.is_empty();
    evicted_streams.extend_from_slice(purged.streaming());
    evicted
}

/// Wait until the pause deadline, or until shutdown when there is no deadline.
async fn wait_out_pause(deadline: Option<Instant>, shutdown: &CancellationToken) {
    match deadline {
        Some(at) => {
            tokio::select! {
                biased;
                () = shutdown.cancelled() => {}
                () = tokio::time::sleep_until(at) => {}
            }
        }
        None => shutdown.cancelled().await,
    }
}
