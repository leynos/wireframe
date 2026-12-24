//! Local operation tickets and their process-wide generation source.
//!
//! A ticket is the framework's local name for one dispatched request. It is
//! never a wire identifier: it has no integer conversion and no public numeric
//! accessor. The generation distinguishes ledgers so a ticket from one
//! connection cannot settle an operation in another.

use std::sync::atomic::{AtomicU64, Ordering};

/// Process-wide source of ledger generations; zero is never issued.
static NEXT_GENERATION: GenerationCounter = GenerationCounter::new(1);

/// Allocate a generation that no live ledger shares.
///
/// Returns `None` once the generation space is exhausted. The last
/// representable value is a sentinel that is never issued, so a ledger never
/// shares a generation with an earlier one.
pub(crate) fn next_generation() -> Option<u64> { NEXT_GENERATION.allocate() }

/// Source of ledger generations for a new pending table.
///
/// Production uses [`next_generation`], the process-wide counter. A driver
/// carries a source so a test can inject exhaustion deterministically without
/// touching the static counter.
pub(crate) type GenerationSource = fn() -> Option<u64>;

/// A counter that hands out distinct, non-zero ledger generations.
///
/// The counter stops at [`u64::MAX`] and reports exhaustion instead of
/// wrapping, so two live ledgers can never share a generation. The type is
/// constructible with an arbitrary start so tests can exercise the boundary.
#[derive(Debug)]
pub(crate) struct GenerationCounter {
    /// Next generation to consider issuing.
    next: AtomicU64,
}

impl GenerationCounter {
    /// Build a counter whose first allocation returns `start`.
    pub(crate) const fn new(start: u64) -> Self {
        Self {
            next: AtomicU64::new(start),
        }
    }

    /// Allocate the next generation, or `None` once the space is exhausted.
    ///
    /// `u64::MAX` is reserved as a sentinel and never issued.
    pub(crate) fn allocate(&self) -> Option<u64> {
        self.next
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                if current == 0 || current == u64::MAX {
                    None
                } else {
                    Some(current + 1)
                }
            })
            .ok()
    }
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

#[cfg(all(test, not(loom)))]
mod tests {
    //! Generation counter boundary coverage.

    use super::GenerationCounter;

    /// The counter issues consecutive generations from its start value.
    #[test]
    fn consecutive_allocations_are_distinct_and_ordered() {
        let counter = GenerationCounter::new(1);
        assert_eq!(counter.allocate(), Some(1));
        assert_eq!(counter.allocate(), Some(2));
        assert_eq!(counter.allocate(), Some(3));
    }

    /// The counter refuses to issue the sentinel or wrap to zero.
    #[test]
    fn exhaustion_fails_closed() {
        let counter = GenerationCounter::new(u64::MAX - 1);
        assert_eq!(counter.allocate(), Some(u64::MAX - 1));
        assert_eq!(counter.allocate(), None);
        assert_eq!(counter.allocate(), None);
    }

    /// A counter started on the sentinel never issues a generation.
    #[test]
    fn sentinel_start_is_already_exhausted() {
        let counter = GenerationCounter::new(u64::MAX);
        assert_eq!(counter.allocate(), None);
    }
}
