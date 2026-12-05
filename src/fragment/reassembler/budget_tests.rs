//! Synthetic-domain tests for the fragment reassembly byte ledger.

use std::num::NonZeroUsize;

use rstest::rstest;

use super::ReassemblyBudget;
use crate::fragment::ReassemblyError;

/// Build a non-zero value from a test literal.
fn nz(value: usize) -> NonZeroUsize { NonZeroUsize::new(value).expect("test values are non-zero") }

#[test]
fn configured_cap_reports_the_attempted_total_and_policy_limit() {
    let mut budget = ReassemblyBudget::new(nz(8), None, Some(nz(5)));

    budget.add_bytes(5).expect("the exact cap fits");
    let error = budget
        .add_bytes(1)
        .expect_err("the cap rejects one byte more");

    assert_eq!(
        error,
        ReassemblyError::AggregateBufferCapExceeded {
            attempted: 6,
            limit: nz(5),
        },
        "the error must carry the attempted total and the configured cap"
    );
    assert_eq!(
        budget.buffered_bytes(),
        5,
        "a rejected reservation must not change the ledger"
    );
}

/// How the ledger's domain limit is configured for an overflow case.
#[derive(Clone, Copy, Debug)]
enum DomainCap {
    /// No aggregate cap; the error reports `NonZeroUsize::MAX`.
    Uncapped,
    /// The cap is the `usize` domain; the error reports that cap.
    UsizeDomain,
}

impl DomainCap {
    /// The configured cap this case installs.
    fn cap(self) -> Option<NonZeroUsize> {
        match self {
            Self::Uncapped => None,
            Self::UsizeDomain => Some(nz(usize::MAX)),
        }
    }

    /// The limit the rejection must report.
    fn reported_limit(self) -> NonZeroUsize {
        match self {
            Self::Uncapped => NonZeroUsize::MAX,
            Self::UsizeDomain => nz(usize::MAX),
        }
    }
}

#[rstest]
#[case::uncapped(DomainCap::Uncapped)]
#[case::usize_domain(DomainCap::UsizeDomain)]
fn ledger_rejects_an_unrepresentable_total(#[case] cap: DomainCap) {
    let mut budget = ReassemblyBudget::new(nz(8), None, cap.cap());

    budget
        .add_bytes(usize::MAX)
        .expect("the domain limit admits usize::MAX");
    let error = budget
        .add_bytes(1)
        .expect_err("used plus one cannot be represented");

    assert_eq!(
        error,
        ReassemblyError::AggregateBufferCapExceeded {
            attempted: usize::MAX,
            limit: cap.reported_limit(),
        },
        "an unrepresentable total reports the sentinel and the configured limit"
    );
    assert_eq!(
        budget.buffered_bytes(),
        usize::MAX,
        "a rejected reservation must not change the ledger"
    );
}
