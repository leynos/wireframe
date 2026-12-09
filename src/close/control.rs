//! Shared close state for one connection.
//!
//! [`CloseControl`] is the meeting point between the tasks that ask for a
//! close and the one connection task that can perform it. Requesters only
//! record intent and cancel a token; they never touch the transport. The
//! connection task reads the intent at its own safe points, and its
//! [`ClosedGuard`] publishes the ending on every exit path.
//!
//! The control moves through four phases, and never backwards:
//!
//! ```text
//! Unattached ──attach──> Open ──request──> Closing ──guard drop──> Closed
//!                          └───────────────guard drop──────────────┘
//! ```
//!
//! A control stays `Unattached` for push queues nobody drives as a server
//! connection, which is why a request against one is refused instead of
//! waiting for a close that can never happen.

use std::sync::{
    Arc,
    Mutex,
    MutexGuard,
    PoisonError,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::{CloseError, CloseMode, CloseOutcome, CloseRequest, deadline_from};
use crate::metrics::close::{CloseOutcomeKind, inc_close_outcome};

/// Where a connection is in its close lifecycle.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    /// No connection task observes this control.
    Unattached,
    /// A connection task is serving its peer.
    Open,
    /// A graceful close was requested and must finish by the instant.
    Draining(Instant),
    /// An immediate close was requested.
    Aborting,
    /// The connection task has ended.
    Closed {
        /// Whether every accepted frame reached the transport first.
        flushed: bool,
    },
}

/// Close intent and terminal state shared by one connection's handles.
#[derive(Debug)]
pub(crate) struct CloseControl {
    /// Current phase; guards every transition.
    phase: Mutex<Phase>,
    /// Cancelled once a graceful close has been requested.
    draining: CancellationToken,
    /// Cancelled once an immediate close has been requested.
    aborting: CancellationToken,
    /// Cancelled once the connection task has ended.
    closed: CancellationToken,
    /// Set by the connection task once every accepted frame was written.
    flushed: AtomicBool,
    /// Accepted push frames that have not reached the transport yet.
    queued: AtomicUsize,
    /// Set as soon as the connection loop is preempted, before its snapshot.
    ///
    /// A server drain can preempt on an earlier deadline than the
    /// connection's own graceful close, so the phase alone would still admit
    /// pushes after the loop can no longer write them.
    preempting: AtomicBool,
}

impl Default for CloseControl {
    fn default() -> Self { Self::new() }
}

impl CloseControl {
    /// Create a control no connection task observes yet.
    pub(crate) fn new() -> Self {
        Self {
            phase: Mutex::new(Phase::Unattached),
            draining: CancellationToken::new(),
            aborting: CancellationToken::new(),
            closed: CancellationToken::new(),
            flushed: AtomicBool::new(false),
            queued: AtomicUsize::new(0),
            preempting: AtomicBool::new(false),
        }
    }

    /// Lock the phase, recovering it if a panicking holder poisoned the lock.
    ///
    /// Every critical section is a plain assignment, so a poisoned lock still
    /// guards a consistent phase.
    fn phase(&self) -> MutexGuard<'_, Phase> {
        self.phase.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Record that a connection task now observes this control.
    ///
    /// Only an unattached control opens; a control that is already open,
    /// closing, or closed is left as it is.
    pub(crate) fn attach(&self) {
        let mut phase = self.phase();
        if *phase == Phase::Unattached {
            *phase = Phase::Open;
        }
    }

    /// Record a close request without waiting for the connection to end.
    ///
    /// # Errors
    ///
    /// Returns [`CloseError::Unattached`] when no connection task observes
    /// this control.
    pub(crate) fn request(&self, mode: CloseMode) -> Result<CloseRequest, CloseError> {
        self.request_at(mode, Instant::now())
    }

    /// Record a close request decided against `now`.
    ///
    /// A caller that already holds the instant the handler or caller decided
    /// the close passes it here, so the graceful deadline starts from that
    /// instant rather than from whenever the request was recorded.
    pub(crate) fn request_at(
        &self,
        mode: CloseMode,
        now: Instant,
    ) -> Result<CloseRequest, CloseError> {
        match mode {
            CloseMode::Graceful { deadline } => self.request_drain_by(deadline_from(now, deadline)),
            CloseMode::Immediate => self.request_abort(),
        }
    }

    /// Record a graceful close that must finish by `deadline`.
    ///
    /// # Errors
    ///
    /// Returns [`CloseError::Unattached`] when no connection task observes
    /// this control.
    pub(crate) fn request_drain_by(&self, deadline: Instant) -> Result<CloseRequest, CloseError> {
        let mut phase = self.phase();
        match *phase {
            Phase::Unattached => Err(CloseError::Unattached),
            Phase::Open => {
                *phase = Phase::Draining(deadline);
                // Cancelled under the lock, so a waiter woken by the token
                // always reads the deadline that woke it.
                self.draining.cancel();
                Ok(CloseRequest::Accepted)
            }
            Phase::Draining(_) | Phase::Aborting => Ok(CloseRequest::AlreadyClosing),
            Phase::Closed { .. } => Ok(CloseRequest::AlreadyClosed),
        }
    }

    /// Record an immediate close, escalating a graceful one still draining.
    fn request_abort(&self) -> Result<CloseRequest, CloseError> {
        let mut phase = self.phase();
        match *phase {
            Phase::Unattached => Err(CloseError::Unattached),
            Phase::Open | Phase::Draining(_) => {
                *phase = Phase::Aborting;
                self.aborting.cancel();
                Ok(CloseRequest::Accepted)
            }
            Phase::Aborting => Ok(CloseRequest::AlreadyClosing),
            Phase::Closed { .. } => Ok(CloseRequest::AlreadyClosed),
        }
    }

    /// Request a close and wait for the connection task to end.
    ///
    /// # Errors
    ///
    /// Returns [`CloseError::Unattached`] when no connection task observes
    /// this control.
    pub(crate) async fn close(&self, mode: CloseMode) -> Result<CloseOutcome, CloseError> {
        if self.request(mode)? == CloseRequest::AlreadyClosed {
            return Ok(CloseOutcome::AlreadyClosed);
        }
        Ok(self.wait_closed().await)
    }

    /// Wait for the connection to end and report its outcome.
    ///
    /// A caller that already recorded its request uses this rather than
    /// [`close`](Self::close), so a connection that ends between the request
    /// and the wait still reports its ending instead of `AlreadyClosed`.
    pub(crate) async fn wait_closed(&self) -> CloseOutcome {
        self.closed.cancelled().await;
        self.ending()
    }

    /// Report how the connection ended.
    ///
    /// Only meaningful once the closed token has fired; an earlier reading is
    /// conservative and reports no flush evidence.
    fn ending(&self) -> CloseOutcome {
        match *self.phase() {
            Phase::Closed { flushed: true } => CloseOutcome::Flushed,
            _ => CloseOutcome::Abandoned,
        }
    }

    /// The instant a requested graceful close must finish by, if one is
    /// draining.
    pub(crate) fn drain_deadline(&self) -> Option<Instant> {
        match *self.phase() {
            Phase::Draining(deadline) => Some(deadline),
            _ => None,
        }
    }

    /// Whether a producer's final check must refuse a push at `now`.
    ///
    /// Once an immediate close is recorded, a graceful deadline has passed, or
    /// the loop was preempted for any other reason, output can no longer be
    /// written, so a producer holding the seal gate must refuse rather than
    /// increment and send after the preemption snapshot. The instant is passed
    /// in so a caller can decide against one reading of the clock.
    pub(crate) fn refuses_new_pushes_at(&self, now: Instant) -> bool {
        if self.preempting.load(Ordering::Acquire) {
            return true;
        }
        match *self.phase() {
            Phase::Aborting | Phase::Closed { .. } => true,
            Phase::Draining(deadline) => now >= deadline,
            Phase::Unattached | Phase::Open => false,
        }
    }

    /// Refuse every later push, because the connection loop is about to be
    /// dropped.
    ///
    /// Called before the preemption snapshot is taken under the seal gate.
    /// The phase may still name a later graceful deadline — a server drain can
    /// preempt earlier — so this marker is what tells a producer that passed
    /// the snapshot that output is over.
    pub(crate) fn refuse_pushes(&self) { self.preempting.store(true, Ordering::Release); }

    /// Whether an immediate close has been requested.
    ///
    /// A preemption under this phase discards output by design; only a
    /// draining deadline passing has a deadline to report.
    pub(crate) fn is_aborting(&self) -> bool { matches!(*self.phase(), Phase::Aborting) }

    /// Whether a close of either kind has been requested and not yet finished.
    pub(crate) fn is_closing(&self) -> bool {
        matches!(*self.phase(), Phase::Draining(_) | Phase::Aborting)
    }

    /// Complete once a graceful close has been requested.
    pub(crate) async fn drain_requested(&self) { self.draining.cancelled().await; }

    /// Complete once the connection's work must be cancelled.
    ///
    /// That is when an immediate close is requested, or when a graceful
    /// close's deadline passes. A graceful close escalated to an immediate one
    /// resolves through the abort token, so the stale deadline is harmless.
    pub(crate) async fn preempted(&self) {
        tokio::select! {
            biased;
            () = self.aborting.cancelled() => {}
            () = self.drain_expired() => {}
        }
    }

    /// Complete once a requested graceful close has run out of time.
    async fn drain_expired(&self) {
        self.draining.cancelled().await;
        match self.drain_deadline() {
            Some(deadline) => tokio::time::sleep_until(deadline).await,
            // Escalated or already closed: the abort token or the connection
            // task's own exit settles the wait instead.
            None => std::future::pending().await,
        }
    }

    /// Count one frame accepted into a push lane.
    pub(crate) fn frame_queued(&self) { self.queued.fetch_add(1, Ordering::AcqRel); }

    /// Count one accepted frame that reached the transport.
    pub(crate) fn frame_written(&self) {
        // The pinned nightly renamed `fetch_update` to `try_update`; Loom's
        // atomics still expose only the old name, so each build uses its own.
        // A write larger than the count would only arise from a producer that
        // never counted its frame, so a saturated zero is left untouched.
        let _update = self
            .queued
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1));
    }

    /// Take the accepted frames that never reached the transport.
    ///
    /// The counter is cleared, so whichever path observes the deadline first
    /// reports the discarded frames exactly once.
    pub(crate) fn take_undelivered(&self) -> usize { self.queued.swap(0, Ordering::AcqRel) }

    /// Record that every accepted frame reached the transport.
    ///
    /// Called by the connection task when a graceful drain completes. The
    /// evidence is published with the ending, when the task's
    /// [`ClosedGuard`] drops.
    pub(crate) fn record_flushed(&self) { self.flushed.store(true, Ordering::Release); }

    /// Publish that the connection task has ended.
    ///
    /// Returns the outcome a requested close should be counted under; the
    /// guard records it, so this transition performs no metric write itself.
    fn finish(&self) -> Option<CloseOutcomeKind> {
        let mut phase = self.phase();
        let flushed = self.flushed.load(Ordering::Acquire);
        let requested = matches!(*phase, Phase::Draining(_) | Phase::Aborting);
        self.queued.store(0, Ordering::Release);
        *phase = Phase::Closed { flushed };
        self.closed.cancel();
        requested.then_some(if flushed {
            CloseOutcomeKind::Flushed
        } else {
            CloseOutcomeKind::Abandoned
        })
    }
}

/// Publishes a connection's ending when its task stops, however it stops.
///
/// A drop guard so that a clean return, an error, an unwinding panic, and a
/// dropped connection future all report the close: a caller awaiting
/// [`CloseControl::close`] must never wait on a connection that is gone. The
/// ending is [`CloseOutcome::Abandoned`] unless the connection task recorded a
/// completed flush first.
pub(crate) struct ClosedGuard(Arc<CloseControl>);

impl ClosedGuard {
    /// Attach the control to the calling connection task and guard its exit.
    pub(crate) fn attach(control: Arc<CloseControl>) -> Self {
        control.attach();
        Self(control)
    }
}

impl Drop for ClosedGuard {
    fn drop(&mut self) {
        if let Some(outcome) = self.0.finish() {
            inc_close_outcome(outcome);
        }
    }
}

#[cfg(test)]
#[path = "control_tests.rs"]
mod tests;
