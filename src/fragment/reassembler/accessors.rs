//! Read-only accessors for the reassembler's retained state.
//!
//! A child module can read the parent's private fields, so these queries live
//! here to keep `reassembler/mod.rs` within the module size limit.

use std::time::Instant;

use super::Reassembler;

impl Reassembler {
    /// Start time of the oldest retained partial, if any.
    ///
    /// The expiry index is ordered by start time, so its first record names the
    /// partial that reaches its deadline first.
    #[must_use]
    pub fn first_partial_start(&self) -> Option<Instant> {
        self.expiry_index
            .first()
            .map(|(started_at, _message_id)| *started_at)
    }
}
