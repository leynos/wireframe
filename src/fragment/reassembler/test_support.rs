//! Test-only oracles for the reassembler's expiry index.
//!
//! These live in a child module so the reassembler's public surface stays free
//! of test-only reads.

use super::{PartialMessage, Reassembler};

impl Reassembler {
    /// Recompute retained payload bytes by scanning the buffered partials.
    ///
    /// The ledger must always match this value; the property tests compare
    /// them after every generated operation.
    pub(crate) fn recompute_buffered_bytes(&self) -> usize {
        self.buffers.values().map(PartialMessage::len).sum()
    }
    /// Number of deadline records held by the expiry index.
    ///
    /// This must always match [`Self::buffered_len`].
    pub(crate) fn expiry_index_len(&self) -> usize { self.expiry_index.len() }

    /// Number of start-time comparisons made by expiry sweeps so far.
    ///
    /// An unexpired push must not grow this counter with the number of live
    /// partials.
    pub(crate) const fn expiry_sweep_checks(&self) -> usize { self.expiry_sweep_checks }
}
