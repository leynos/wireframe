//! Test-only oracles for the running totals and expiry index.
//!
//! These live in a child module so the state's public surface stays free of
//! test-only reads. They compare the incrementally maintained values against
//! full recomputations and capture the state a refused admission must leave
//! untouched.

use std::time::Instant;

use super::MessageAssemblyState;
use crate::message_assembler::{MessageKey, StreamingAssemblyId, accounting::AssemblySnapshot};

/// Snapshot of one live streaming assembly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StreamingSnapshot {
    /// Message key the assembly is registered under.
    pub(crate) key: MessageKey,
    /// Identity that distinguishes it from a reuse of the key.
    pub(crate) id: StreamingAssemblyId,
    /// Instant the first frame arrived at, which fixes its expiry.
    pub(crate) started_at: Instant,
}

/// Snapshot of the buffered and streaming state for refusal assertions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StateSnapshot {
    /// Buffered partials, ledger totals and the deadline index.
    pub(crate) buffered: AssemblySnapshot,
    /// Live streaming assemblies ordered by key.
    pub(crate) streaming: Vec<StreamingSnapshot>,
    /// Streaming identities evicted during admission and awaiting reporting.
    pub(crate) deferred_evictions: Vec<StreamingAssemblyId>,
}

impl MessageAssemblyState {
    /// Snapshot the whole assembly state without rescanning the map.
    ///
    /// Deliberately seeded tests use this instead of a full rescan, because a
    /// seeded ledger intentionally disagrees with the sum of retained partials.
    pub(crate) fn snapshot(&self) -> StateSnapshot {
        let mut streaming: Vec<_> = self
            .streaming_assemblies
            .iter()
            .map(|(key, partial)| StreamingSnapshot {
                key: *key,
                id: partial.id(),
                started_at: partial.started_at,
            })
            .collect();
        streaming.sort_by_key(|entry| entry.key);
        StateSnapshot {
            buffered: self.assemblies.snapshot(),
            streaming,
            deferred_evictions: self.deferred_streaming_evictions.clone(),
        }
    }

    /// Seed the running payload total without retaining payload bytes.
    ///
    /// Overflow tests construct numeric ledgers directly instead of allocating
    /// buffers near `usize::MAX`.
    pub(crate) fn seed_buffered_payload_bytes(&mut self, bytes: usize) {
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

    /// Whether every buffered deadline record names a live partial, and every
    /// live partial has a record with its start time.
    pub(crate) fn buffered_index_matches_live_keys(&self) -> bool {
        self.assemblies.index_matches_live_keys()
    }

    /// Number of deadline records held by the streaming expiry index.
    ///
    /// This must always match [`Self::streaming_count`].
    pub(crate) fn indexed_streaming_deadlines(&self) -> usize { self.streaming_expiries.len() }
}
