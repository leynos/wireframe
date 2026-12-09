//! Attribution and reporting for a close that preempts the connection loop.
//!
//! The loop's own control flow lives in
//! [`super::connection_close`]. This module owns what a preemption means for
//! diagnostics: which cause it is recorded under, and how the frames a
//! producer had already counted are reported once.

use std::sync::Arc;

use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::debug;

use crate::{
    app::{Envelope, PushWriteDiagnostics},
    close::CloseControl,
    codec::FrameCodec,
    connection::ConnectionActor,
    hooks::ErasedProtocolError,
    metrics::close::{ClosePreemptionCause, inc_close_preemption},
    push::queues::seal,
};

/// Why the connection loop was dropped before it returned.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Preemption {
    /// A graceful close ran out of time.
    GracefulClose,
    /// An immediate close was requested.
    ImmediateClose,
    /// The server's drain deadline passed.
    ServerDrain,
}

impl Preemption {
    /// Stable label used in structured diagnostics.
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::GracefulClose | Self::ImmediateClose => "close_request",
            Self::ServerDrain => "server_drain",
        }
    }

    /// How this preemption is recorded in the preemption counter.
    pub(super) const fn cause(self) -> ClosePreemptionCause {
        match self {
            Self::GracefulClose | Self::ImmediateClose => ClosePreemptionCause::CloseRequest,
            Self::ServerDrain => ClosePreemptionCause::ServerDrain,
        }
    }

    /// Whether the discarded output is counted as an immediate-close loss.
    pub(super) const fn is_immediate(self) -> bool { matches!(self, Self::ImmediateClose) }
}

/// How and where a preempting close reports the frames it discarded.
#[derive(Clone)]
pub(super) struct DiscardReporting {
    /// Identity attached to the bounded warning and counter.
    pub(super) diagnostics: PushWriteDiagnostics,
    /// Gate ordering the snapshot with a producer's final check and send.
    pub(super) gate: Arc<seal::SealGate>,
}

impl DiscardReporting {
    /// Gather the reporting inputs from the connection's actor.
    ///
    /// The actor owns both the connection's identity and the gate its push
    /// producers use, so a caller that has the actor needs no separate
    /// plumbing to report a preemption.
    pub(super) fn from_actor<F>(
        actor: &ConnectionActor<Envelope, ErasedProtocolError, F::Frame>,
    ) -> Self
    where
        F: FrameCodec,
    {
        Self {
            diagnostics: super::stream_pushes::push_diagnostics::<F>(actor),
            gate: actor.seal_gate(),
        }
    }
}

/// Record a preemption and the frames it discarded.
///
/// The state that refuses later pushes is set first, so a producer entering
/// the seal gate after this point cannot enqueue output the dropped loop will
/// never write. Diagnostics are emitted after the snapshot, under their own
/// boundary, rather than by the control-flow unit that observed the close.
pub(super) fn record_preemption(
    reporting: DiscardReporting,
    close: &CloseControl,
    preemption: Preemption,
    started: Instant,
) {
    close.refuse_pushes();
    inc_close_preemption(preemption.cause());
    report_discarded(reporting, close, preemption, started);
    debug!(
        stage = "connection_close",
        cause = preemption.as_str(),
        "connection work cancelled by a close request"
    );
}

/// Report accepted frames a preempting close dropped before the writer ran.
///
/// The writer takes the same count when it observes the deadline first, so
/// each frame is reported once.
fn report_discarded(
    reporting: DiscardReporting,
    close: &CloseControl,
    preemption: Preemption,
    started: Instant,
) {
    let DiscardReporting { diagnostics, gate } = reporting;
    // The gate orders this snapshot with a producer's final check and send: a
    // producer that has passed its check either completes before the count is
    // taken, or observes the refused phase under the gate and does not send.
    // Diagnostics are emitted only after the gate is released.
    let discarded = {
        let _gate = seal::enter(&gate);
        close.take_undelivered()
    };
    if discarded == 0 {
        return;
    }
    if preemption.is_immediate() {
        diagnostics.record_close_immediate(started.elapsed(), discarded);
    } else {
        diagnostics.record_close_deadline(started.elapsed(), discarded);
    }
}

/// Classify a close-control preemption for attribution.
pub(super) fn close_preemption(close: &CloseControl) -> Preemption {
    if close.is_aborting() {
        Preemption::ImmediateClose
    } else {
        Preemption::GracefulClose
    }
}

/// Why a write may not start before the drain reaches it.
#[derive(Clone, Copy)]
pub(super) enum WriteStop {
    /// The close deadline has passed.
    Deadline,
    /// The server stopped at the same time.
    Shutdown,
}

/// The bound that stops the drain before `now`, if any.
pub(super) fn stop_before_write(
    deadline: Option<Instant>,
    shutdown: &CancellationToken,
    now: Instant,
) -> Option<WriteStop> {
    if deadline.is_none_or(|at| at > now) {
        return None;
    }
    if shutdown.is_cancelled() {
        return Some(WriteStop::Shutdown);
    }
    Some(WriteStop::Deadline)
}
