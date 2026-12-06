//! Running accounting and expiry indexing for in-flight assemblies.
//!
//! [`AssemblyTracker`] owns the map of partial assemblies together with the
//! values derived from it: the exact payload bytes retained across every
//! partial and one deadline record per live partial. Keeping the three
//! together makes each mutation update them as one step, so aggregate budgets
//! read a running total instead of rescanning the map on every frame, and
//! expiry visits only the assemblies whose deadlines have actually passed.
//!
//! The payload total is held in the shared [`RetainedBytes`] adapter. Its
//! ledger is uncapped — the aggregate connection and in-flight limits remain
//! Wireframe policy over the charged total — but it still rejects a total that
//! cannot be represented in `usize`.

use std::{
    collections::{BTreeSet, HashMap, hash_map::Entry},
    time::{Duration, Instant},
};

use super::{
    MessageAssemblyError,
    MessageKey,
    budget::{MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES, uncapped_overflow_error},
    partial::PartialAssembly,
};
use crate::retained_bytes::RetainedBytes;

/// Partial assemblies plus their running byte total and deadline index.
#[derive(Debug)]
pub(super) struct AssemblyTracker {
    /// Live partial assemblies keyed by protocol message key.
    assemblies: HashMap<MessageKey, PartialAssembly>,
    /// Exact payload bytes retained across every partial.
    retained: RetainedBytes,
    /// One `(started_at, key)` record per live partial, ordered by deadline.
    expiry_index: BTreeSet<(Instant, MessageKey)>,
}

impl AssemblyTracker {
    /// Create an empty tracker.
    pub(super) fn new() -> Self {
        Self {
            assemblies: HashMap::new(),
            retained: RetainedBytes::new(None),
            expiry_index: BTreeSet::new(),
        }
    }

    /// Number of live partial assemblies.
    pub(super) fn len(&self) -> usize { self.assemblies.len() }

    /// Whether `key` already has a live partial assembly.
    pub(super) fn contains_key(&self, key: MessageKey) -> bool {
        self.assemblies.contains_key(&key)
    }

    /// Mutably borrow the partial assembly for `key`.
    pub(super) fn get_mut(&mut self, key: MessageKey) -> Option<&mut PartialAssembly> {
        self.assemblies.get_mut(&key)
    }

    /// Insert a newly admitted partial assembly and account for its bytes.
    ///
    /// The retained payload is reserved before either collection changes, so a
    /// rejected reservation leaves the tracker untouched. An occupied key is
    /// reported as a duplicate rather than replacing the live partial.
    ///
    /// # Errors
    ///
    /// Returns [`MessageAssemblyError::DuplicateFirstFrame`] when `key`
    /// already has a live partial, or the aggregate overflow sentinel when the
    /// payload cannot be represented in the ledger's domain.
    pub(super) fn insert(
        &mut self,
        key: MessageKey,
        partial: PartialAssembly,
    ) -> Result<(), MessageAssemblyError> {
        let Entry::Vacant(vacant) = self.assemblies.entry(key) else {
            return Err(MessageAssemblyError::DuplicateFirstFrame { key });
        };
        let retained = partial.retained_len();
        self.retained
            .try_reserve(retained)
            .map_err(|_| uncapped_overflow_error(key))?;
        let started_at = partial.started_at();
        vacant.insert(partial);
        let inserted = self.expiry_index.insert((started_at, key));
        debug_assert!(inserted, "expiry record inserted twice for one key");
        Ok(())
    }

    /// Append an admitted continuation body and account for its bytes.
    ///
    /// The reservation happens before the buffer grows. A reservation failure
    /// leaves the map untouched; the caller frees the offending partial so a
    /// frame that was never charged is not retained.
    ///
    /// # Errors
    ///
    /// Returns the aggregate overflow sentinel when the ledger cannot represent
    /// the new total. A defensive miss (no live partial) returns the same
    /// sentinel without changing the ledger.
    pub(super) fn append_body(
        &mut self,
        key: MessageKey,
        body: &[u8],
    ) -> Result<(), MessageAssemblyError> {
        let Some(partial) = self.assemblies.get_mut(&key) else {
            debug_assert!(false, "continuation body appended without a live partial");
            return Err(uncapped_overflow_error(key));
        };
        if self.retained.try_reserve(body.len()).is_err() {
            return Err(uncapped_overflow_error(key));
        }
        partial.push_body(body);
        Ok(())
    }

    /// Remove the partial assembly for `key`, releasing its bytes and deadline.
    pub(super) fn take(&mut self, key: MessageKey) -> Option<PartialAssembly> {
        let partial = self.assemblies.remove(&key)?;
        self.release_partial(&partial);
        self.expiry_index.remove(&(partial.started_at(), key));
        Some(partial)
    }

    /// Remove partials whose age has reached `timeout`, returning their keys.
    ///
    /// The index is ordered by start time, so this visits only the expired
    /// prefix and stops at the first assembly still within its timeout. An
    /// idle purge therefore costs O(1) rather than a scan of every partial.
    pub(super) fn purge_expired_at(&mut self, now: Instant, timeout: Duration) -> Vec<MessageKey> {
        let mut evicted = Vec::new();
        while let Some(&(started_at, key)) = self.expiry_index.first() {
            if now.saturating_duration_since(started_at) < timeout {
                break;
            }
            self.expiry_index.remove(&(started_at, key));
            if let Some(partial) = self.assemblies.remove(&key) {
                self.release_partial(&partial);
                evicted.push(key);
            }
        }
        evicted
    }

    /// Release a removed partial's charge exactly once.
    fn release_partial(&mut self, partial: &PartialAssembly) {
        if self.retained.release(partial.retained_len()).is_err() {
            debug_assert!(false, "assembly ledger over-release");
        }
    }

    /// Exact payload and metadata bytes retained across all partials.
    #[must_use]
    pub(super) const fn total_buffered_bytes(&self) -> usize { self.retained.used() }

    /// Bytes charged against aggregate budgets.
    ///
    /// Retained payload plus a fixed per-entry cost for every live partial, so
    /// an assembly carrying no payload still consumes budget. The arithmetic is
    /// checked; a total that `usize` cannot represent saturates to
    /// [`usize::MAX`], which admission then rejects as an overflow.
    pub(super) fn total_charged_bytes(&self) -> usize {
        self.assemblies
            .len()
            .checked_mul(MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES)
            .and_then(|entry_bytes| self.retained.used().checked_add(entry_bytes))
            .unwrap_or(usize::MAX)
    }

    /// Replace the payload ledger with a synthetic use for boundary tests.
    #[cfg(test)]
    pub(super) fn seed_synthetic_retained(&mut self, used: bytebudget::ByteCount) {
        self.retained = RetainedBytes::with_synthetic_state(bytebudget::ByteCount::MAX, used);
    }

    /// Number of deadline records, which must equal the live partial count.
    #[cfg(test)]
    pub(super) fn indexed_deadlines(&self) -> usize { self.expiry_index.len() }

    /// Recompute retained bytes by scanning the map.
    ///
    /// Test-only oracle for the running total.
    #[cfg(test)]
    pub(super) fn recompute_buffered_bytes(&self) -> usize {
        self.assemblies
            .values()
            .map(PartialAssembly::buffered_bytes)
            .sum()
    }

    /// Whether every deadline record names a live partial, and every live
    /// partial has a record with its start time.
    ///
    /// Test-only oracle for the index contents.
    #[cfg(test)]
    pub(super) fn index_matches_live_keys(&self) -> bool {
        self.expiry_index.len() == self.assemblies.len()
            && self.expiry_index.iter().all(|(started_at, key)| {
                self.assemblies
                    .get(key)
                    .is_some_and(|partial| partial.started_at() == *started_at)
            })
    }
}
