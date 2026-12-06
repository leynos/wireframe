//! Loom-only inspection of a push handle's shared state.
//!
//! The Loom models in `crates/wireframe-loom/tests/push_dlq.rs` drive
//! [`PushHandle`] from concurrent threads, but they must observe the
//! dead-letter accounting without taking part in a push. This module wraps the
//! handle's [`PushHandleInner`] for that purpose. It exposes the pending drop
//! count, the reports the throttled diagnostic has taken, and a seeding hook
//! that places the finite counter near `usize::MAX` before producers start.
//!
//! [`DeadLetterState`] owns the state being inspected. The probe is compiled
//! only under `cfg(loom)` and is not part of the production API; ordinary tests
//! reach the same state through `PushQueues` behaviour instead.
//!
//! [`PushHandle`]: super::PushHandle
//! [`PushHandleInner`]: super::PushHandleInner
//! [`DeadLetterState`]: super::dlq::DeadLetterState

use super::{handle::PushHandleInner, sync::Arc};

/// Instrumentation helper exposing internal counters when running under loom.
pub struct PushHandleProbe<F> {
    /// The handle's shared state, read without taking part in any push.
    inner: Arc<PushHandleInner<F>>,
}

impl<F> PushHandleProbe<F> {
    /// Wrap a handle's shared state for inspection.
    pub(super) const fn new(inner: Arc<PushHandleInner<F>>) -> Self { Self { inner } }

    /// Return the number of drops the dead-letter queue refused since the last
    /// report.
    ///
    /// A frame the dead-letter queue accepted is not counted, and neither is a
    /// push made when no dead-letter queue is configured.
    #[must_use]
    pub fn dlq_drop_count(&self) -> usize { self.inner.dead_letter.pending_count() }

    /// Return the total number of drops the throttled diagnostic has reported.
    ///
    /// Only models whose counts stay below saturation may use this total; a
    /// saturated report is inspected through `reports` instead.
    #[must_use]
    pub fn dlq_reported_count(&self) -> usize { self.inner.dead_letter.reported_count() }

    /// Return every drop report taken so far, in take order.
    ///
    /// Each entry is the reported count and whether it is a lower bound,
    /// mirroring the warning's `dropped=` and `dropped_lower_bound=` fields.
    #[must_use]
    pub fn reports(&self) -> Vec<(usize, bool)> {
        self.inner
            .dead_letter
            .reports()
            .into_iter()
            .map(|report| (report.count(), report.is_lower_bound()))
            .collect()
    }

    /// Seed the pending drop count before any producer runs.
    ///
    /// A model uses this to place the tally at its finite limit without
    /// recording billions of refusals. It is valid only before producers
    /// start: a seed racing a refusal or a take is just another interleaving.
    pub fn seed_pending(&self, pending: usize) { self.inner.dead_letter.seed_pending(pending); }
}
