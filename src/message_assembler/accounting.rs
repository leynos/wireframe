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
    collections::{BTreeSet, HashMap},
    time::{Duration, Instant},
};

use super::{
    MessageAssemblyError,
    MessageKey,
    budget::{checked_charged_total, uncapped_overflow_error},
    partial::PartialAssembly,
};
use crate::retained_bytes::RetainedBytes;

/// Partial assemblies plus their running byte total and deadline index.
#[derive(Debug)]
pub(super) struct AssemblyTracker {
    /// Live partial assemblies keyed by protocol message key.
    assemblies: HashMap<MessageKey, PartialAssembly>,
    /// Exact payload and metadata bytes retained across every partial.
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
    /// The retained payload is reserved before the map or deadline index
    /// changes, so a rejected reservation leaves the tracker untouched.
    ///
    /// # Errors
    ///
    /// Returns the aggregate overflow sentinel when the ledger cannot
    /// represent the retained payload. Admission proves the charged total
    /// representable first, so this is a defensive guard.
    pub(super) fn insert(
        &mut self,
        key: MessageKey,
        partial: PartialAssembly,
    ) -> Result<(), MessageAssemblyError> {
        let retained = partial.retained_len();
        self.retained
            .try_reserve(retained)
            .map_err(|_| uncapped_overflow_error(key))?;
        let started_at = partial.started_at();
        if let Some(previous) = self.assemblies.insert(key, partial) {
            debug_assert!(false, "assembly inserted for a key with a live partial");
            self.release_partial(&previous);
            self.expiry_index.remove(&(previous.started_at(), key));
        }
        let inserted = self.expiry_index.insert((started_at, key));
        debug_assert!(inserted, "expiry record inserted twice for one key");
        debug_assert!(
            self.checked_total_charged_bytes().is_some(),
            "admission must leave the charged total representable after insert"
        );
        Ok(())
    }

    /// Append an admitted continuation body and account for its bytes.
    ///
    /// The reservation happens before the buffer grows, so a refused
    /// reservation leaves the map untouched.
    ///
    /// # Errors
    ///
    /// Returns the aggregate overflow sentinel when the ledger cannot
    /// represent the new total. Admission proves the charged total
    /// representable first, so this is a defensive guard.
    pub(super) fn append_body(
        &mut self,
        key: MessageKey,
        body: &[u8],
    ) -> Result<(), MessageAssemblyError> {
        let Some(partial) = self.assemblies.get_mut(&key) else {
            debug_assert!(false, "continuation body appended without a live partial");
            return Err(uncapped_overflow_error(key));
        };
        self.retained
            .try_reserve(body.len())
            .map_err(|_| uncapped_overflow_error(key))?;
        partial.push_body(body);
        debug_assert!(
            self.checked_total_charged_bytes().is_some(),
            "admission must leave the charged total representable after append"
        );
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
    /// an assembly carrying no payload still consumes budget.
    ///
    /// Admission refuses an unrepresentable charged total, so a state that
    /// admission produced always has a representable one. Seeded or otherwise
    /// corrupted state falls back to saturation; debug builds assert the
    /// invariant first.
    pub(super) fn total_charged_bytes(&self) -> usize {
        let charged = self.checked_total_charged_bytes();
        debug_assert!(
            charged.is_some(),
            "charged bytes must be representable once admission has accepted them"
        );
        charged.unwrap_or(usize::MAX)
    }

    /// Bytes charged against aggregate budgets, or `None` when unrepresentable.
    ///
    /// This is the input aggregate admission compares: it carries the overflow
    /// signal instead of erasing it through saturation.
    pub(super) fn checked_total_charged_bytes(&self) -> Option<usize> {
        checked_charged_total(self.retained.used(), self.assemblies.len())
    }

    /// Start time of the oldest live partial, if any.
    ///
    /// The expiry index is ordered by start time, so its first record names the
    /// partial that reaches its deadline first.
    pub(super) fn first_partial_start(&self) -> Option<Instant> {
        self.expiry_index
            .first()
            .map(|(started_at, _key)| *started_at)
    }

    /// Number of deadline records, which must equal the live partial count.
    #[cfg(test)]
    pub(super) fn indexed_deadlines(&self) -> usize { self.expiry_index.len() }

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

    /// Seed the running payload total without retaining payload bytes.
    ///
    /// Test-only: overflow tests construct numeric ledgers directly instead of
    /// allocating buffers near `usize::MAX`.
    #[cfg(test)]
    pub(super) fn seed_buffered_payload_bytes(&mut self, bytes: usize) {
        self.retained.seed_used(bytes);
    }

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
}

/// Snapshot of one live buffered partial for refusal assertions.
#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BufferedSnapshot {
    /// Message key the partial is registered under.
    pub(crate) key: MessageKey,
    /// First-frame metadata retained by the partial.
    pub(crate) metadata: Vec<u8>,
    /// Body bytes accumulated so far.
    pub(crate) body: Vec<u8>,
    /// Debug rendering of the ordering state.
    pub(crate) series: String,
    /// Clock reading at which the assembly began.
    pub(crate) started_at: Instant,
}

/// Snapshot of the buffered ledger for refusal assertions.
#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AssemblySnapshot {
    /// Live partials ordered by key, with their contents.
    pub(crate) buffered: Vec<BufferedSnapshot>,
    /// Running payload total.
    pub(crate) payload_bytes: usize,
    /// Charged total, or `None` when the seeded ledger is unrepresentable.
    pub(crate) charged_bytes: Option<usize>,
    /// Number of deadline records.
    pub(crate) deadline_records: usize,
}

#[cfg(test)]
impl AssemblyTracker {
    /// Snapshot every buffered partial and the running totals.
    pub(crate) fn snapshot(&self) -> AssemblySnapshot {
        let mut buffered: Vec<_> = self
            .assemblies
            .iter()
            .map(|(key, partial)| BufferedSnapshot {
                key: *key,
                metadata: partial.metadata().to_vec(),
                body: partial.body().to_vec(),
                series: partial.series_debug(),
                started_at: partial.started_at(),
            })
            .collect();
        buffered.sort_by_key(|entry| entry.key);
        AssemblySnapshot {
            buffered,
            payload_bytes: self.retained.used(),
            charged_bytes: self.checked_total_charged_bytes(),
            deadline_records: self.expiry_index.len(),
        }
    }
}
