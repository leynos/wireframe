//! Crate-private adapter over [`bytebudget`] for retained-payload accounting.
//!
//! Reassembly and message assembly both retain payload bytes across several
//! collections and must reject a frame that would exceed a connection-wide
//! cap. This adapter is the one place that converts between the callers'
//! `usize` domain and `bytebudget`'s fixed `u64` accounting domain, so both
//! paths share exact reservation and release behaviour instead of maintaining
//! parallel ad hoc ledgers.
//!
//! The adapter deliberately contains no protocol policy. Limits, error
//! categories, expiry rules, and the choice of which bytes to charge stay in
//! the owning Wireframe module.

use std::num::NonZeroUsize;

use bytebudget::{ByteBudget, ByteCount, OverRelease};

/// Why a reservation was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReservationFailure {
    /// The attempted total fits in `usize`, but the ledger's limit refused it.
    Limit {
        /// Retained bytes the ledger would hold after the reservation.
        attempted: usize,
    },
    /// The attempted total cannot be represented in `usize`.
    Unrepresentable,
}

impl ReservationFailure {
    /// The attempted total as a caller-facing `usize` sentinel.
    ///
    /// An unrepresentable total is reported as [`usize::MAX`], matching the
    /// existing overflow sentinel used by both accounting paths.
    #[must_use]
    pub(crate) const fn attempted(self) -> usize {
        match self {
            Self::Limit { attempted } => attempted,
            Self::Unrepresentable => usize::MAX,
        }
    }
}

/// Why a release was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReleaseFailure {
    /// The release amount is not representable in the accounting domain.
    Unrepresentable,
    /// The ledger holds fewer bytes than the release attempted.
    OverRelease(OverRelease),
}

/// Exact retained-byte accounting beneath an optional cap.
///
/// The ledger owns one [`ByteBudget`]. Its limit is the configured cap when
/// one is supplied, and the widest `usize` the accounting domain can represent
/// when the owner is uncapped. That domain limit keeps every successful
/// reservation convertible back to `usize` without truncation.
#[derive(Debug)]
pub(crate) struct RetainedBytes {
    /// Fixed-limit primitive that maintains `used <= limit`.
    budget: ByteBudget,
    /// Cap the owner configured, retained so errors report policy rather than
    /// the derived domain limit.
    configured_cap: Option<NonZeroUsize>,
}

impl RetainedBytes {
    /// Create a ledger bounded by `cap`, or by the `usize` domain when `None`.
    pub(crate) fn new(cap: Option<NonZeroUsize>) -> Self {
        Self {
            budget: ByteBudget::new(limit_for(cap)),
            configured_cap: cap,
        }
    }

    /// The configured cap, or `None` when the ledger is uncapped.
    #[must_use]
    pub(crate) const fn configured_cap(&self) -> Option<NonZeroUsize> { self.configured_cap }

    /// Retained bytes in the callers' `usize` domain.
    ///
    /// The domain invariant makes the saturation branch unreachable: a
    /// successful reservation never exceeds `usize::MAX`. The fallback exists
    /// so a future domain change cannot silently truncate a count.
    #[must_use]
    pub(crate) const fn used(&self) -> usize { count_to_usize_saturating(self.budget.used()) }

    /// Whether `len` more bytes would fit, without mutating the ledger.
    ///
    /// # Errors
    ///
    /// Returns [`ReservationFailure::Limit`] when the attempt would exceed the
    /// limit, and [`ReservationFailure::Unrepresentable`] when the attempted
    /// total cannot be expressed in `usize`.
    pub(crate) fn check(&self, len: usize) -> Result<(), ReservationFailure> {
        let (amount, attempted) = self.measure(len)?;
        if self.budget.can_reserve(amount) {
            Ok(())
        } else {
            Err(ReservationFailure::Limit { attempted })
        }
    }

    /// Reserve `len` bytes, leaving the ledger unchanged on failure.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`Self::check`].
    pub(crate) fn try_reserve(&mut self, len: usize) -> Result<(), ReservationFailure> {
        self.check(len)?;
        let (amount, attempted) = self.measure(len)?;
        self.budget
            .try_reserve(amount)
            .map_err(|_| ReservationFailure::Limit { attempted })
    }

    /// Release `len` bytes that a previous reservation charged.
    ///
    /// # Errors
    ///
    /// Returns [`ReleaseFailure::OverRelease`] when `len` exceeds the current
    /// use, and [`ReleaseFailure::Unrepresentable`] when `len` cannot be
    /// expressed in the accounting domain. Both leave the ledger unchanged.
    pub(crate) fn release(&mut self, len: usize) -> Result<(), ReleaseFailure> {
        let Ok(amount) = ByteCount::try_from(len) else {
            return Err(ReleaseFailure::Unrepresentable);
        };
        self.budget
            .release(amount)
            .map_err(ReleaseFailure::OverRelease)
    }

    /// Convert one length and derive the total a reservation would produce.
    fn measure(&self, len: usize) -> Result<(ByteCount, usize), ReservationFailure> {
        let amount = ByteCount::try_from(len).map_err(|_| ReservationFailure::Unrepresentable)?;
        let attempted_count = self
            .budget
            .used()
            .checked_add(amount)
            .ok_or(ReservationFailure::Unrepresentable)?;
        let attempted =
            count_to_usize(attempted_count).ok_or(ReservationFailure::Unrepresentable)?;
        Ok((amount, attempted))
    }

    /// Replace the current use with a synthetic count, preserving the limit.
    ///
    /// Test-only: overflow tests construct numeric ledgers instead of
    /// allocating buffers near `usize::MAX`. For an uncapped ledger the domain
    /// limit admits every `usize`.
    #[cfg(test)]
    pub(crate) fn seed_used(&mut self, bytes: usize) {
        let used = ByteCount::try_from(bytes).expect("a usize fits the accounting domain");
        let limit = self.budget.limit();
        let mut budget = ByteBudget::new(limit);
        budget
            .try_reserve(used)
            .expect("a seeded use fits the domain limit");
        self.budget = budget;
    }

    /// Build a ledger with a policy cap and a synthetic use for boundary tests.
    ///
    /// The ledger limit is raised to hold the seed when necessary, so a test
    /// can start from an already-over-limit total. The configured cap remains
    /// available to the owner, which enforces it explicitly.
    #[cfg(test)]
    pub(crate) fn with_seed(cap: Option<NonZeroUsize>, used: usize) -> Self {
        let policy_limit = limit_for(cap);
        let used_count = ByteCount::try_from(used).expect("a usize fits the accounting domain");
        let ledger_limit = policy_limit.max(used_count);
        let mut budget = ByteBudget::new(ledger_limit);
        budget
            .try_reserve(used_count)
            .expect("the ledger limit admits the seed");
        Self {
            budget,
            configured_cap: cap,
        }
    }

    /// Build a ledger with a synthetic limit and use for boundary tests.
    ///
    /// Production code can only reach large uses by retaining that many real
    /// bytes; tests use this constructor to exercise domain overflow without
    /// allocating an enormous map or buffer.
    #[cfg(test)]
    pub(crate) fn with_synthetic_state(limit: ByteCount, used: ByteCount) -> Self {
        let mut budget = ByteBudget::new(limit);
        budget
            .try_reserve(used)
            .expect("synthetic use must fit the synthetic limit");
        Self {
            budget,
            configured_cap: None,
        }
    }
}

/// Build the accounting limit for an optional caller cap.
///
/// A cap that the accounting domain cannot represent is clamped to
/// [`ByteCount::MAX`]. `None` becomes the largest `usize` the domain can hold,
/// so an uncapped ledger still rejects totals that cannot be represented.
fn limit_for(cap: Option<NonZeroUsize>) -> ByteCount {
    cap.map_or_else(domain_limit, |configured| {
        ByteCount::try_from(configured.get()).unwrap_or(ByteCount::MAX)
    })
}

/// The widest byte count the callers' `usize` domain can represent.
fn domain_limit() -> ByteCount { ByteCount::try_from(usize::MAX).unwrap_or(ByteCount::MAX) }

/// Convert an accounting count to `usize`, saturating when it is larger.
#[expect(
    clippy::cast_possible_truncation,
    reason = "the comparison proves the value fits usize; a guarded cast is the only \
              const-compatible conversion"
)]
const fn count_to_usize_saturating(count: ByteCount) -> usize {
    let bytes = count.get();
    if bytes > usize::MAX as u64 {
        usize::MAX
    } else {
        bytes as usize
    }
}

/// Convert an accounting count to `usize`, or `None` when it does not fit.
const fn count_to_usize(count: ByteCount) -> Option<usize> {
    let bytes = count.get();
    if bytes > usize::MAX as u64 {
        None
    } else {
        Some(count_to_usize_saturating(count))
    }
}

#[cfg(test)]
#[path = "retained_bytes_tests.rs"]
mod tests;
