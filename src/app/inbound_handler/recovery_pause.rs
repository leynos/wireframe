//! Waiting out a recovery quarantine pause.
//!
//! A pause deliberately stops frame processing, but it must not extend the
//! life of an assembly whose expiry falls inside it. The wait therefore wakes
//! at the earlier of the pause end and the next assembly deadline, purging
//! expired assemblies as they come due.

use std::time::Duration;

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
    let deadline = tokio::time::Instant::now() + duration;
    loop {
        let now = tokio::time::Instant::now();
        let remaining = deadline.saturating_duration_since(now);
        // Wake at the earlier of the two deadlines and purge when the assembly
        // one wins.
        let next_expiry = message_assembly
            .as_ref()
            .and_then(MessageAssemblyState::next_expiry)
            .map(tokio::time::Instant::from_std)
            .map(|at| at.saturating_duration_since(now));
        let wait = next_expiry.map_or(remaining, |expiry| remaining.min(expiry));
        tokio::select! {
            biased;
            () = shutdown.cancelled() => return,
            () = tokio::time::sleep(wait) => {}
        }
        if tokio::time::Instant::now() >= deadline {
            return;
        }
        let purged = purge_expired_assemblies(message_assembly);
        if purged.is_empty() {
            // The converted deadline was already past without the state
            // agreeing it was due, which a paused timer clock can report.
            // Wait out the pause rather than spin on that deadline.
            tokio::select! {
                biased;
                () = shutdown.cancelled() => {}
                () = tokio::time::sleep(remaining) => {}
            }
            return;
        }
        evicted_streams.extend_from_slice(purged.streaming());
    }
}
