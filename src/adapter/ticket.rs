//! Local operation tickets and their process-wide generation source.
//!
//! A ticket is the framework's local name for one dispatched request. It is
//! never a wire identifier: it has no integer conversion and no public numeric
//! accessor. The generation distinguishes ledgers so a ticket from one
//! connection cannot settle an operation in another.

use std::sync::atomic::{AtomicU64, Ordering};

/// Process-wide source of ledger generations; zero is never issued.
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

/// Allocate a generation that no live ledger shares.
///
/// `fetch_add` is available on both the standard library and Loom. The
/// explicit saturation check keeps the final generation from wrapping straight
/// back to an earlier one; reaching it would need `2^64` ledgers in one
/// process.
pub(crate) fn next_generation() -> u64 {
    let previous = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
    if previous == 0 || previous == u64::MAX {
        NEXT_GENERATION.store(u64::MAX, Ordering::Relaxed);
        return u64::MAX;
    }
    previous
}

/// Framework-local name for one dispatched request.
///
/// A ticket is `Copy` because diagnostics may repeat it, and comparable so a
/// ledger can match it. It deliberately offers no conversion to or from an
/// integer.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct OperationTicket {
    /// Ordinal within the issuing ledger.
    ordinal: u64,
    /// Generation of the ledger that issued the ticket.
    generation: u64,
}

impl OperationTicket {
    /// Build a ticket from an issuing ledger's ordinal and generation.
    pub(super) const fn new(ordinal: u64, generation: u64) -> Self {
        Self {
            ordinal,
            generation,
        }
    }

    /// Ordinal within the issuing ledger, for matching inside the adapter.
    pub(super) const fn ordinal(self) -> u64 { self.ordinal }

    /// Generation of the issuing ledger, for foreign-session rejection.
    pub(super) const fn generation(self) -> u64 { self.generation }
}
