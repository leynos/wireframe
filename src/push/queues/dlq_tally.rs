//! Finite-range accounting for dead-letter drop reports.
//!
//! The pending-drop counter is a `usize`, so an unbounded stream of refusals
//! can exhaust its range. Wrapping would silently lose drops in release builds
//! and panic in checked builds; either way the diagnostic would present a
//! fabricated exact count. This tally instead saturates at `usize::MAX` and
//! marks a take that observes that value as a lower bound, so a report can say
//! "at least this many" rather than claiming information it no longer has.
//!
//! Saturation is lossy in one direction only. Every refusal is either counted
//! exactly, covered by a saturated take that reports `usize::MAX` with
//! [`TakenDrops::is_lower_bound`] set, or still pending. A take clears the
//! pending count with `swap(0)`, so reporting and resetting stay atomic; only
//! the refusals beyond the representable limit of a saturated epoch are
//! absorbed, and the lower-bound flag says so.

use super::sync::{AtomicUsize, Ordering};

/// Apply `update` to the pending counter and return the previous value.
///
/// Standard atomics renamed this compare-exchange update from `fetch_update`
/// to `try_update`; Loom 0.7.2 still exposes the old name. The tally selects
/// whichever operation the build provides, with relaxed orderings in both.
#[cfg(not(loom))]
fn update_pending<F>(pending: &AtomicUsize, update: F) -> Result<usize, usize>
where
    F: FnMut(usize) -> Option<usize>,
{
    pending.try_update(Ordering::Relaxed, Ordering::Relaxed, update)
}

/// Apply `update` to the pending counter and return the previous value.
///
/// This is the Loom build's name for the same compare-exchange update; see
/// the standard-library variant above.
#[cfg(loom)]
fn update_pending<F>(pending: &AtomicUsize, update: F) -> Result<usize, usize>
where
    F: FnMut(usize) -> Option<usize>,
{
    pending.fetch_update(Ordering::Relaxed, Ordering::Relaxed, update)
}

/// One take from a [`DropTally`], with whether its count is exact.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct TakenDrops {
    /// Drops pending when the take linearized.
    count: usize,
    /// Whether the tally had saturated, making `count` a lower bound.
    is_lower_bound: bool,
}

impl TakenDrops {
    /// Drops taken; exact unless [`Self::is_lower_bound`] is true.
    #[must_use]
    pub(super) const fn count(self) -> usize { self.count }

    /// Whether the tally saturated, so the count means "at least this many".
    ///
    /// # Examples
    ///
    /// ```text
    /// // After the tally saturates at usize::MAX:
    /// taken.count() -> usize::MAX
    /// taken.is_lower_bound() -> true
    /// ```
    #[must_use]
    pub(super) const fn is_lower_bound(self) -> bool { self.is_lower_bound }
}

/// Pending dead-letter drop count with a finite, saturating range.
///
/// # Examples
///
/// An ordinary refusal counts exactly, and a take reports and clears it:
///
/// ```text
/// let tally = DropTally::default();
/// tally.record_refusal() -> 1
/// tally.record_refusal() -> 2
/// tally.take() -> TakenDrops { count: 2, is_lower_bound: false }
/// tally.take() -> TakenDrops { count: 0, is_lower_bound: false }
/// ```
///
/// At the limit the tally stops counting rather than wrapping. The take that
/// observes `usize::MAX` reports a lower bound, so its count means "at least
/// this many" rather than an exact number:
///
/// ```text
/// // Seek the pending count to usize::MAX.
/// tally.take() -> TakenDrops { count: usize::MAX, is_lower_bound: true }
/// ```
///
/// # Invariant
///
/// Below `usize::MAX`, every refusal since the previous take is counted
/// exactly once, so the taken count and the count left pending conserve the
/// refusals. A refusal that would pass `usize::MAX` leaves the tally at
/// `usize::MAX` instead; later refusals in that epoch cannot be distinguished
/// from it, and the next take returns `usize::MAX` with
/// [`TakenDrops::is_lower_bound`] set. Below saturation, a take clears the
/// epoch with `swap(0)`, so a refusal is either taken or left pending, never
/// both. Only the excess of a saturated epoch is unaccounted, and the
/// lower-bound flag says so rather than claiming an exact total.
#[derive(Default)]
pub(super) struct DropTally {
    /// Drops counted since the previous take.
    pending: AtomicUsize,
}

impl DropTally {
    /// Count one refused dead-letter send and return the count now pending.
    ///
    /// The return value drives the diagnostic cadence. It saturates with the
    /// tally: at `usize::MAX` it keeps returning `usize::MAX`, which is a
    /// lower bound rather than an exact number of drops.
    ///
    /// # Examples
    ///
    /// ```text
    /// let tally = DropTally::default();
    /// tally.record_refusal() -> 1
    /// tally.record_refusal() -> 2
    /// ```
    #[must_use]
    pub(super) fn record_refusal(&self) -> usize {
        let previous = match update_pending(&self.pending, |count| Some(count.saturating_add(1))) {
            Ok(previous) | Err(previous) => previous,
        };
        previous.saturating_add(1)
    }

    /// Take the pending count, resetting it atomically.
    ///
    /// The take is linearized against [`Self::record_refusal`]: a refusal is
    /// either included here or remains pending for the next take. A take that
    /// observes `usize::MAX` reports a lower bound, because saturated refusals
    /// cannot be separated from the sentinel.
    ///
    /// # Examples
    ///
    /// ```text
    /// tally.record_refusal(); // pending = 1
    /// tally.take() -> TakenDrops { count: 1, is_lower_bound: false }
    /// tally.take() -> TakenDrops { count: 0, is_lower_bound: false }
    /// ```
    #[must_use]
    pub(super) fn take(&self) -> TakenDrops {
        let count = self.pending.swap(0, Ordering::Relaxed);
        TakenDrops {
            count,
            is_lower_bound: count == usize::MAX,
        }
    }

    /// Pending drops that no take has reported yet.
    #[cfg(any(test, loom))]
    #[must_use]
    pub(super) fn pending(&self) -> usize { self.pending.load(Ordering::SeqCst) }

    /// Seed the pending count for a boundary test or a Loom model.
    ///
    /// Call this only before any producer can reach the tally. A seed that
    /// races a refusal or a take is just another interleaving, but the tests
    /// using it assert against a known starting count.
    #[cfg(any(test, loom))]
    pub(super) fn seed_pending(&self, pending: usize) {
        self.pending.store(pending, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    //! Boundary coverage for the finite-range tally.

    use proptest::prelude::*;
    use rstest::rstest;

    use super::DropTally;

    /// A tally holding `pending` drops without recording them one by one.
    fn tally_at(pending: usize) -> DropTally {
        let tally = DropTally::default();
        tally.seed_pending(pending);
        tally
    }

    /// A refusal counts exactly below the limit and saturates at it.
    ///
    /// The seed and expected count cover an ordinary increment, reaching the
    /// last representable value, and a refusal that would pass it.
    #[rstest]
    #[case::below_the_limit(0, 1)]
    #[case::at_the_last_representable_value(usize::MAX - 1, usize::MAX)]
    #[case::at_the_limit(usize::MAX, usize::MAX)]
    fn recording_a_refusal_counts_or_saturates(#[case] seed: usize, #[case] expected: usize) {
        let tally = tally_at(seed);

        assert_eq!(tally.record_refusal(), expected);
        assert_eq!(tally.pending(), expected);
    }

    /// A saturated take is flagged as a lower bound and clears the epoch.
    #[test]
    fn taking_a_saturated_tally_flags_a_lower_bound_and_resets() {
        let tally = tally_at(usize::MAX);

        let taken = tally.take();

        assert_eq!(taken.count(), usize::MAX);
        assert!(taken.is_lower_bound());
        assert_eq!(tally.pending(), 0);
    }

    /// A take below the limit is exact and also resets.
    #[test]
    fn taking_an_exact_tally_reports_an_exact_count() {
        let tally = tally_at(3);

        let taken = tally.take();

        assert_eq!(taken.count(), 3);
        assert!(!taken.is_lower_bound());
        assert_eq!(tally.pending(), 0);
    }

    /// After a saturated take, counting starts again from zero.
    #[test]
    fn recording_after_a_take_starts_a_new_epoch() {
        let tally = tally_at(usize::MAX);
        assert_eq!(tally.take().count(), usize::MAX);

        assert_eq!(tally.record_refusal(), 1);
        assert_eq!(tally.pending(), 1);
    }

    /// Apply one refusal to the tally and to the unbounded model.
    fn apply_refusal(tally: &DropTally, pending: &mut u128) {
        *pending += 1;
        assert_eq!(
            tally.record_refusal() as u128,
            (*pending).min(usize::MAX as u128)
        );
    }

    /// Apply one take to the tally and to the unbounded model.
    fn apply_take(tally: &DropTally, pending: &mut u128) {
        let taken = tally.take();
        assert_eq!(taken.count() as u128, (*pending).min(usize::MAX as u128));
        assert_eq!(taken.is_lower_bound(), *pending >= usize::MAX as u128);
        *pending = 0;
    }

    proptest! {
        /// Any sequence of refusals and takes tracks an unbounded model,
        /// saturating exactly at the representable limit.
        #[test]
        fn operations_follow_the_saturating_model(
            seed in prop_oneof![0usize..=64usize, (usize::MAX - 64)..=usize::MAX],
            operations in prop::collection::vec(any::<bool>(), 0..=32),
        ) {
            let tally = DropTally::default();
            tally.seed_pending(seed);
            let mut pending = seed as u128;
            for is_refusal in operations {
                if is_refusal {
                    apply_refusal(&tally, &mut pending);
                } else {
                    apply_take(&tally, &mut pending);
                }
                prop_assert_eq!(
                    tally.pending() as u128,
                    pending.min(usize::MAX as u128)
                );
            }
        }
    }
}
