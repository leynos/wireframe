//! Test-only oracles for the running totals and expiry index.
//!
//! These live in a child module so the state's public surface stays free of
//! test-only reads. They compare the incrementally maintained values against
//! full recomputations.

use super::MessageAssemblyState;

/// Snapshot of the buffered ledger, used to prove that a refusal changed
/// nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LedgerSnapshot {
    /// Live buffered partial assemblies.
    pub(crate) buffered_count: usize,
    /// Running payload total, excluding the per-entry charge.
    pub(crate) buffered_bytes: usize,
    /// Charged total, or `None` when the seeded ledger is unrepresentable.
    pub(crate) charged_bytes: Option<usize>,
    /// Deadline records in the buffered expiry index.
    pub(crate) indexed_deadlines: usize,
}

impl MessageAssemblyState {
    /// Snapshot the buffered ledger without rescanning the map.
    ///
    /// Deliberately seeded tests use this instead of a full rescan, because a
    /// seeded ledger intentionally disagrees with the sum of retained partials.
    pub(crate) fn ledger_snapshot(&self) -> LedgerSnapshot {
        LedgerSnapshot {
            buffered_count: self.assemblies.len(),
            buffered_bytes: self.assemblies.total_buffered_bytes(),
            charged_bytes: self.assemblies.checked_total_charged_bytes(),
            indexed_deadlines: self.assemblies.indexed_deadlines(),
        }
    }

    /// Seed the running payload total without retaining payload bytes.
    ///
    /// Overflow tests construct numeric ledgers directly instead of allocating
    /// buffers near `usize::MAX`.
    pub(crate) const fn seed_buffered_payload_bytes(&mut self, bytes: usize) {
        self.assemblies.seed_buffered_payload_bytes(bytes);
    }

    /// Charged total as an option, avoiding the public accessor's debug
    /// assertion on deliberately seeded ledgers.
    pub(crate) fn checked_total_charged_bytes(&self) -> Option<usize> {
        self.assemblies.checked_total_charged_bytes()
    }

    /// Recompute retained bytes by scanning the assembly map.
    ///
    /// The running total must always match this value.
    pub(crate) fn recompute_buffered_bytes(&self) -> usize {
        self.assemblies.recompute_buffered_bytes()
    }

    /// Number of deadline records held by the buffered expiry index.
    ///
    /// This must always match [`Self::buffered_count`].
    pub(crate) fn indexed_deadlines(&self) -> usize { self.assemblies.indexed_deadlines() }

    /// Number of deadline records held by the streaming expiry index.
    ///
    /// This must always match [`Self::streaming_count`].
    pub(crate) fn indexed_streaming_deadlines(&self) -> usize { self.streaming_expiries.len() }
}
