//! Test-only oracles for the running totals and expiry index.
//!
//! These live in a child module so the state's public surface stays free of
//! test-only reads. They compare the incrementally maintained values against
//! full recomputations.

use super::MessageAssemblyState;

impl MessageAssemblyState {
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

    /// Whether every buffered deadline record names a live partial, and every
    /// live partial has a record with its start time.
    pub(crate) fn buffered_index_matches_live_keys(&self) -> bool {
        self.assemblies.index_matches_live_keys()
    }

    /// Seed the payload ledger with a synthetic use for boundary tests.
    pub(crate) fn seed_synthetic_retained_bytes(&mut self, used: bytebudget::ByteCount) {
        self.assemblies.seed_synthetic_retained(used);
    }

    /// Number of deadline records held by the streaming expiry index.
    ///
    /// This must always match [`Self::streaming_count`].
    pub(crate) fn indexed_streaming_deadlines(&self) -> usize { self.streaming_expiries.len() }
}
