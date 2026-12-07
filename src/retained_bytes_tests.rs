//! Boundary, overflow, and lifecycle tests for the retained-byte adapter.

use std::num::NonZeroUsize;

use bytebudget::ByteCount;
use proptest::prelude::*;

use super::{ReleaseFailure, ReservationFailure, RetainedBytes, count_to_usize_saturating};

/// Build a non-zero limit from a test value.
fn nz(value: usize) -> NonZeroUsize { NonZeroUsize::new(value).expect("test limits are non-zero") }

#[test]
fn exact_limit_is_accepted_and_one_more_is_rejected() {
    let mut ledger = RetainedBytes::new(Some(nz(5)));

    ledger.try_reserve(5).expect("the exact limit fits");
    assert_eq!(ledger.used(), 5);

    let failure = ledger
        .try_reserve(1)
        .expect_err("limit plus one must be rejected");
    assert_eq!(failure, ReservationFailure::Limit { attempted: 6 });
    assert_eq!(ledger.used(), 5, "a rejected reservation mutates nothing");
}

#[test]
fn check_reports_the_attempted_total_without_mutating() {
    let mut ledger = RetainedBytes::new(Some(nz(5)));
    ledger.try_reserve(3).expect("three bytes fit");

    assert_eq!(
        ledger.check(3),
        Err(ReservationFailure::Limit { attempted: 6 })
    );
    assert_eq!(ledger.check(2), Ok(()));
    assert_eq!(ledger.used(), 3, "checks never change the ledger");
}

#[test]
fn zero_reservation_is_a_no_op_at_the_limit() {
    let mut ledger = RetainedBytes::new(Some(nz(5)));
    ledger.try_reserve(5).expect("the exact limit fits");

    ledger.try_reserve(0).expect("zero always fits");
    assert_eq!(ledger.used(), 5);
}

#[test]
fn usize_max_is_reservable_on_an_uncapped_ledger() {
    let mut ledger = RetainedBytes::new(None);

    ledger
        .try_reserve(usize::MAX)
        .expect("the domain limit admits usize::MAX");
    assert_eq!(ledger.used(), usize::MAX);
}

#[test]
fn reservation_beyond_the_accounting_domain_is_unrepresentable() {
    let mut ledger = RetainedBytes::with_synthetic_state(ByteCount::MAX, ByteCount::MAX);

    let failure = ledger
        .try_reserve(1)
        .expect_err("used plus one overflows the accounting domain");
    assert_eq!(failure, ReservationFailure::Unrepresentable);
    assert_eq!(failure.attempted(), usize::MAX);
    assert_eq!(ledger.used(), usize::MAX, "the ledger is unchanged");
}

#[test]
fn release_returns_charged_bytes_once() {
    let mut ledger = RetainedBytes::new(Some(nz(8)));
    ledger.try_reserve(8).expect("eight bytes fit");

    ledger
        .release(3)
        .expect("three charged bytes are releasable");
    assert_eq!(ledger.used(), 5);

    let failure = ledger.release(6).expect_err("six bytes exceed the use");
    assert!(
        matches!(failure, ReleaseFailure::OverRelease(_)),
        "releasing more than is charged must report an over-release"
    );
    assert_eq!(ledger.used(), 5, "a rejected release mutates nothing");
}

#[test]
fn configured_cap_is_retained_for_error_construction() {
    let cap = nz(17);
    assert_eq!(
        RetainedBytes::new(Some(cap)).configured_cap(),
        Some(cap),
        "a configured cap is reported to the owner"
    );
    assert_eq!(
        RetainedBytes::new(None).configured_cap(),
        None,
        "an uncapped ledger reports no cap"
    );
}

#[test]
fn const_conversion_saturates_at_usize_max() {
    const ZERO: usize = count_to_usize_saturating(ByteCount::ZERO);
    const ORDINARY: usize = count_to_usize_saturating(ByteCount::new(42));
    const MAX: usize = count_to_usize_saturating(ByteCount::MAX);

    assert_eq!(ZERO, 0);
    assert_eq!(ORDINARY, 42);
    assert_eq!(MAX, usize::MAX);
}

/// One operation in the generated reserve/release sequence.
#[derive(Clone, Copy, Debug)]
enum Operation {
    /// Reserve the named number of bytes.
    Reserve(usize),
    /// Release the named number of bytes.
    Release(usize),
}

/// Generate a small reservation or release so the model reaches both
/// acceptance and rejection without allocating.
fn operation() -> impl Strategy<Value = Operation> {
    prop_oneof![
        (0_usize..=64).prop_map(Operation::Reserve),
        (0_usize..=64).prop_map(Operation::Release),
    ]
}

proptest! {
    /// Reservations and releases agree with a `u128` model against a synthetic
    /// narrow limit, and every rejection leaves the ledger unchanged.
    #[test]
    fn reserve_and_release_match_a_u128_model(
        limit in 1_usize..=256,
        operations in proptest::collection::vec(operation(), 0..32),
    ) {
        let cap = NonZeroUsize::new(limit).expect("generated limits are non-zero");
        let mut ledger = RetainedBytes::new(Some(cap));
        let mut model: u128 = 0;

        for operation in operations {
            match operation {
                Operation::Reserve(len) => {
                    let len_wide = u128::try_from(len).expect("usize fits u128");
                    let attempted = model + len_wide;
                    let outcome = ledger.try_reserve(len);
                    if attempted <= u128::try_from(limit).expect("usize fits u128") {
                        prop_assert_eq!(outcome, Ok(()));
                        model = attempted;
                    } else {
                        prop_assert_eq!(
                            outcome,
                            Err(ReservationFailure::Limit {
                                attempted: usize::try_from(attempted)
                                    .expect("the generated model stays representable"),
                            })
                        );
                    }
                }
                Operation::Release(len) => {
                    let len_wide = u128::try_from(len).expect("usize fits u128");
                    let outcome = ledger.release(len);
                    if len_wide <= model {
                        prop_assert_eq!(outcome, Ok(()));
                        model -= len_wide;
                    } else {
                        prop_assert!(matches!(outcome, Err(ReleaseFailure::OverRelease(_))));
                    }
                }
            }

            prop_assert_eq!(
                u128::try_from(ledger.used()).expect("used fits u128"),
                model,
                "the ledger must match the model after every operation"
            );
        }
    }
}
