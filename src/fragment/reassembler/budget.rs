//! Shared admission, accounting, and expiry-index helpers for reassembly
//! buffers.

use std::{
    collections::{
        BTreeSet,
        hash_map::{OccupiedEntry, VacantEntry},
    },
    num::NonZeroUsize,
    time::Instant,
};

use super::PartialMessage;
use crate::{
    fragment::{MessageId, ReassemblyError},
    retained_bytes::RetainedBytes,
};

/// Mutable bookkeeping shared by the admission and removal paths.
///
/// The budget and the expiry index are always updated together: a partial that
/// leaves the buffer map must release its bytes and its deadline record in the
/// same step, or a later expiry sweep could evict a reused message id early.
pub(super) struct Bookkeeping<'a> {
    /// Admission limits and retained-byte accounting.
    pub(super) budget: &'a mut ReassemblyBudget,
    /// One `(started_at, message id)` record per buffered partial.
    pub(super) expiry_index: &'a mut BTreeSet<(Instant, u64)>,
}

/// Store an admitted partial and record the start time that orders its expiry.
///
/// Callers reach here only after every admission check has passed, so the index
/// never holds a record for a partial that was never buffered.
pub(super) fn insert_indexed_partial(
    bookkeeping: &mut Bookkeeping<'_>,
    vacant: VacantEntry<'_, MessageId, PartialMessage>,
    partial: PartialMessage,
) {
    let message_id = *vacant.key();
    let record = (partial.started_at(), message_id.get());
    vacant.insert(partial);
    // The index must be maintained in release builds too, so the mutation
    // stays outside the debug-only assertion.
    let inserted = bookkeeping.expiry_index.insert(record);
    debug_assert!(inserted, "expiry record inserted twice for one partial");
}

/// Remove a buffered partial, release its bytes, and drop its deadline record.
///
/// Completion and rejection use this helper. The timeout sweep in
/// `purge_expired_at` drops the index record and calls
/// `ReassemblyBudget::remove_partial` directly for timed-out partials.
pub(super) fn remove_indexed_partial(
    bookkeeping: &mut Bookkeeping<'_>,
    occupied: OccupiedEntry<'_, MessageId, PartialMessage>,
) -> PartialMessage {
    let message_id = *occupied.key();
    let partial = bookkeeping.budget.remove_partial(occupied);
    let removed = bookkeeping
        .expiry_index
        .remove(&(partial.started_at(), message_id.get()));
    debug_assert!(removed, "buffered partial had no expiry record");
    partial
}

/// Per-connection limits and exact accounting for retained partial payloads.
#[derive(Debug)]
pub(super) struct ReassemblyBudget {
    /// Hard cap preventing one reconstructed message from growing unbounded.
    max_message_size: NonZeroUsize,
    /// Optional cap preventing too many incomplete messages at once.
    max_concurrent_partials: Option<NonZeroUsize>,
    /// Exact total payload bytes currently retained in the reassembly map,
    /// bounded by the configured aggregate cap when one was supplied.
    retained: RetainedBytes,
}

impl ReassemblyBudget {
    /// Create a fresh budget with no retained payload bytes.
    pub(super) fn new(
        max_message_size: NonZeroUsize,
        max_concurrent_partials: Option<NonZeroUsize>,
        max_buffered_bytes: Option<NonZeroUsize>,
    ) -> Self {
        Self {
            max_message_size,
            max_concurrent_partials,
            retained: RetainedBytes::new(max_buffered_bytes),
        }
    }

    /// Reject a message that exceeds the configured per-message cap.
    pub(super) const fn assert_within_message_limit(
        &self,
        message_id: MessageId,
        attempted: usize,
    ) -> Result<(), ReassemblyError> {
        if attempted > self.max_message_size.get() {
            return Err(ReassemblyError::MessageTooLarge {
                message_id,
                attempted,
                limit: self.max_message_size,
            });
        }
        Ok(())
    }

    /// Return the per-message size cap for overflow reporting.
    pub(super) const fn max_message_size(&self) -> NonZeroUsize { self.max_message_size }

    /// Reject a newly retained message when the concurrent partial cap is full.
    pub(super) const fn assert_within_partial_limit(
        &self,
        buffered_partials: usize,
    ) -> Result<(), ReassemblyError> {
        if let Some(limit) = self.max_concurrent_partials {
            let attempted = buffered_partials.saturating_add(1);
            if attempted > limit.get() {
                return Err(ReassemblyError::TooManyConcurrentPartials { attempted, limit });
            }
        }
        Ok(())
    }

    /// Add retained bytes when the aggregate cap permits the growth.
    ///
    /// # Errors
    ///
    /// Returns [`ReassemblyError::AggregateBufferCapExceeded`] when the sum is
    /// unrepresentable or exceeds the configured cap, or when the ledger
    /// refuses the reservation. An unrepresentable attempt is reported with
    /// `attempted: usize::MAX`; an uncapped ledger reports `NonZeroUsize::MAX`
    /// as the limit.
    pub(super) fn add_bytes(&mut self, additional: usize) -> Result<(), ReassemblyError> {
        let limit = self.retained.configured_cap().unwrap_or(NonZeroUsize::MAX);
        let Some(attempted) = self.retained.used().checked_add(additional) else {
            return Err(ReassemblyError::AggregateBufferCapExceeded {
                attempted: usize::MAX,
                limit,
            });
        };
        if attempted > limit.get() {
            return Err(ReassemblyError::AggregateBufferCapExceeded { attempted, limit });
        }
        self.retained.try_reserve(additional).map_err(|failure| {
            ReassemblyError::AggregateBufferCapExceeded {
                attempted: failure.attempted(),
                limit,
            }
        })
    }

    /// Release bytes when a partial leaves the in-flight map.
    pub(super) fn release_bytes(&mut self, bytes: usize) {
        if self.retained.release(bytes).is_err() {
            debug_assert!(false, "reassembly byte count underflow");
        }
    }

    /// Remove a partial and release its contribution from aggregate accounting.
    pub(super) fn remove_partial(
        &mut self,
        occupied: OccupiedEntry<'_, MessageId, PartialMessage>,
    ) -> PartialMessage {
        let partial = occupied.remove();
        self.release_bytes(partial.len());
        partial
    }

    /// Return the number of retained payload bytes.
    #[must_use]
    pub(super) const fn buffered_bytes(&self) -> usize { self.retained.used() }

    /// Seed the retained-byte counter without an admission check.
    ///
    /// Test-only: overflow tests construct numeric ledgers directly instead of
    /// allocating payloads near `usize::MAX`. The synthetic ledger accepts the
    /// seed even when it is already past the configured cap; `add_bytes`
    /// enforces the cap explicitly.
    #[cfg(test)]
    pub(super) fn seed_buffered_bytes(&mut self, bytes: usize) {
        self.retained = RetainedBytes::with_seed(self.retained.configured_cap(), bytes);
    }
}
