//! Synthetic-domain tests for the fragment reassembly byte ledger.

use std::num::NonZeroUsize;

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

#[test]
fn uncapped_ledger_rejects_an_unrepresentable_total() {
    let mut budget = ReassemblyBudget::new(nz(8), None, None);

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
            limit: NonZeroUsize::MAX,
        },
        "an uncapped overflow reports the sentinel and the uncapped limit"
    );
    assert_eq!(budget.buffered_bytes(), usize::MAX);
}

#[test]
fn configured_domain_limit_rejects_an_unrepresentable_total() {
    let mut budget = ReassemblyBudget::new(nz(8), None, Some(nz(usize::MAX)));

    budget
        .add_bytes(usize::MAX)
        .expect("the configured limit is the usize domain");
    let error = budget
        .add_bytes(1)
        .expect_err("used plus one cannot be represented");

    assert_eq!(
        error,
        ReassemblyError::AggregateBufferCapExceeded {
            attempted: usize::MAX,
            limit: nz(usize::MAX),
        },
        "the error must report the configured limit, not the domain limit"
    );
}
