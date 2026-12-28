//! Witness identifiers and settlement counters for fault-script tests.
//!
//! Each reply context reports completion, abandonment and drop by identifier.
//! The runner checks these counts to detect duplicate settlement and leaks.

use std::{
    collections::HashMap,
    sync::{
        Arc,
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use wireframe::adapter::AbandonCause;

/// Counts recorded for one witness identifier.
#[derive(Clone, Copy, Debug, Default)]
pub struct WitnessCounts {
    /// Times the context reached adapter `complete`.
    pub complete: u32,
    /// Times the context reached adapter `abandon`.
    pub abandon: u32,
    /// Times the context's `Drop` ran.
    pub drop: u32,
    /// Abandonments reported as cancelled.
    pub cancelled: u32,
    /// Abandonments reported as processing panicked.
    pub panicked: u32,
}

impl WitnessCounts {
    /// Return an error when settlement or drop happened a number of times
    /// other than exactly once.
    pub fn verify(self, witness: u64) -> Result<(), String> {
        if self.complete + self.abandon != 1 {
            return Err(format!(
                "witness {witness} settled {} times (complete {}, abandon {})",
                self.complete + self.abandon,
                self.complete,
                self.abandon
            ));
        }
        if self.drop != 1 {
            return Err(format!("witness {witness} dropped {} times", self.drop));
        }
        Ok(())
    }
}

/// Shared witness counters for one script run.
#[derive(Clone, Debug, Default)]
pub struct WitnessLog {
    entries: Arc<Mutex<HashMap<u64, WitnessCounts>>>,
    next_id: Arc<AtomicU64>,
}

impl WitnessLog {
    /// Allocate the next witness identifier.
    pub fn allocate(&self) -> u64 {
        let witness = self.next_id.fetch_add(1, Ordering::Relaxed);
        // A leaked context emits no events, but must still fail verification.
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(witness)
            .or_default();
        witness
    }

    fn entry(entries: &mut HashMap<u64, WitnessCounts>, witness: u64) -> &mut WitnessCounts {
        entries.entry(witness).or_default()
    }

    /// Record adapter completion for `witness`.
    pub fn record_complete(&self, witness: u64) {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::entry(&mut entries, witness).complete += 1;
    }

    /// Record adapter abandonment for `witness`.
    pub fn record_abandon(&self, witness: u64, cause: AbandonCause) {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let counts = Self::entry(&mut entries, witness);
        counts.abandon += 1;
        if cause == AbandonCause::Cancelled {
            counts.cancelled += 1;
        }
        if cause == AbandonCause::ProcessingPanicked {
            counts.panicked += 1;
        }
    }

    /// Record a reply context drop for `witness`.
    pub fn record_drop(&self, witness: u64) {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::entry(&mut entries, witness).drop += 1;
    }

    /// Verify every witness settled once and dropped once.
    pub fn verify(&self) -> Result<usize, String> {
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut ids: Vec<u64> = entries.keys().copied().collect();
        ids.sort_unstable();
        for id in &ids {
            let Some(counts) = entries.get(id) else {
                continue;
            };
            counts.verify(*id)?;
        }
        Ok(ids.len())
    }

    /// Number of abandoned witnesses reported as cancelled.
    pub fn cancelled_abandons(&self) -> u32 {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .map(|counts| counts.cancelled)
            .sum()
    }

    /// Number of abandoned witnesses reported as panicked.
    pub fn panicked_abandons(&self) -> u32 {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .map(|counts| counts.panicked)
            .sum()
    }
}

/// Reply context carrying one witness identifier.
#[derive(Debug)]
pub struct WitnessContext {
    /// Witness identifier allocated for this reply context.
    pub(super) witness: u64,
    /// Shared log that records this context's settlement and drop.
    log: WitnessLog,
}

impl WitnessContext {
    /// Build a context for `witness` that reports to `log`.
    pub(super) fn new(witness: u64, log: WitnessLog) -> Self { Self { witness, log } }
}

impl Drop for WitnessContext {
    fn drop(&mut self) { self.log.record_drop(self.witness); }
}

#[test]
fn verification_rejects_an_allocated_witness_without_events() {
    let log = WitnessLog::default();
    let witness = log.allocate();
    assert!(log.verify().is_err(), "unsettled witness passed");
    log.record_complete(witness);
    assert!(log.verify().is_err(), "missing drop passed");
    log.record_drop(witness);
    assert_eq!(log.verify(), Ok(1));
}
