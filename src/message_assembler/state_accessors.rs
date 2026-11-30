//! Configuration and accounting accessors for [`MessageAssemblyState`].
//!
//! These live in a child module so the state machine stays inside the
//! repository's file-size budget. They read the buffered assembly tracker and
//! the streaming map directly, keeping the two totals and the concurrent cap
//! consistent with the state they describe.

use std::num::NonZeroUsize;

use super::MessageAssemblyState;
use crate::message_assembler::{MessageAssemblyError, MessageKey};

impl MessageAssemblyState {
    /// Cap the number of assemblies that may be in flight at once.
    ///
    /// The cap counts buffered and streaming assemblies together and is
    /// checked only when a first frame would start a new one. `None` leaves the
    /// count uncapped, the default for [`Self::new`] and [`Self::with_budgets`].
    #[must_use]
    pub const fn with_max_concurrent_assemblies(mut self, limit: Option<NonZeroUsize>) -> Self {
        self.max_concurrent_assemblies = limit;
        self
    }

    /// Reject a first frame that would exceed the concurrent-assembly cap.
    ///
    /// Single-frame messages never reach this check because they retain no
    /// partial state; a duplicate key has already been rejected by its caller.
    pub(in crate::message_assembler) fn assert_within_concurrent_limit(
        &self,
        key: MessageKey,
    ) -> Result<(), MessageAssemblyError> {
        if let Some(limit) = self.max_concurrent_assemblies {
            let attempted = self
                .assemblies
                .len()
                .saturating_add(self.streaming_assemblies.len())
                .saturating_add(1);
            if attempted > limit.get() {
                return Err(MessageAssemblyError::TooManyConcurrentAssemblies {
                    key,
                    attempted,
                    limit,
                });
            }
        }
        Ok(())
    }

    /// Total payload and metadata bytes retained across all buffered assemblies.
    ///
    /// Read from the running total, never recomputed by scanning. Streaming
    /// assemblies retain no payload and are excluded.
    #[must_use]
    pub const fn total_buffered_bytes(&self) -> usize { self.assemblies.total_buffered_bytes() }

    /// Bytes charged against the aggregate budgets.
    ///
    /// [`Self::total_buffered_bytes`] plus a fixed per-entry charge, so a
    /// buffered assembly carrying no payload is not free.
    #[must_use]
    pub fn total_charged_bytes(&self) -> usize { self.assemblies.total_charged_bytes() }

    /// Number of buffered partial assemblies currently retained.
    #[must_use]
    pub fn buffered_count(&self) -> usize { self.assemblies.len() }
}
