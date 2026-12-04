//! Regression tests for the bounded work of deadline-indexed fragment expiry
//! (issue #829).
//!
//! These cover the number of deadlines inspected per push and the index's
//! bookkeeping across every admission and removal path.

use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

use rstest::rstest;

use super::expiry_test_support::{
    TIMEOUT,
    first,
    header,
    purge,
    push_and_index,
    push_ok,
    reassembler_with_caps,
};
use crate::fragment::{FragmentError, Reassembler, ReassemblyError};

#[rstest]
#[case(1)]
#[case(16)]
#[case(256)]
#[case(4096)]
fn unexpired_push_inspects_at_most_one_deadline(#[case] live_partials: usize) {
    let base = Instant::now();
    let mut reassembler = reassembler_with_caps(64, None, None);
    for id in 0..live_partials {
        let message_id = u64::try_from(id).expect("test id fits in u64");
        push_ok(&mut reassembler, first(message_id), &[], base);
    }

    let before = reassembler.expiry_sweep_checks();
    let message_id = u64::try_from(live_partials).expect("test id fits in u64");
    push_ok(&mut reassembler, first(message_id), &[], base);
    let checks = reassembler.expiry_sweep_checks() - before;

    assert_eq!(
        checks, 1,
        "an unexpired push must inspect exactly one deadline with {live_partials} live partials",
    );
    assert_eq!(
        reassembler.buffered_len(),
        live_partials + 1,
        "every first fragment must remain buffered",
    );
}

#[test]
fn partial_expiry_inspects_each_deadline_once_plus_one_live_guard() {
    let base = Instant::now();
    let mut reassembler = reassembler_with_caps(64, None, None);
    for id in 0..4 {
        push_ok(&mut reassembler, first(id), &[], base);
    }
    for id in 4..7 {
        push_ok(
            &mut reassembler,
            first(id),
            &[],
            base + Duration::from_secs(10),
        );
    }

    let before = reassembler.expiry_sweep_checks();
    let evicted = purge(&mut reassembler, base + TIMEOUT);
    let checks = reassembler.expiry_sweep_checks() - before;

    assert_eq!(checks, 5, "four expired records plus one live guard");
    assert_eq!(
        evicted,
        BTreeSet::from([0, 1, 2, 3]),
        "only the earlier series expire",
    );
    assert_eq!(
        reassembler.buffered_len(),
        3,
        "the later series remain buffered",
    );
}

#[test]
fn full_expiry_inspects_only_the_expired_records() {
    let base = Instant::now();
    let mut reassembler = reassembler_with_caps(64, None, None);
    for id in 0..4 {
        push_ok(&mut reassembler, first(id), &[], base);
    }

    let before = reassembler.expiry_sweep_checks();
    let evicted = purge(&mut reassembler, base + TIMEOUT);
    assert_eq!(
        reassembler.expiry_sweep_checks() - before,
        4,
        "each expired record is inspected exactly once",
    );
    assert_eq!(
        evicted,
        BTreeSet::from([0, 1, 2, 3]),
        "every expired series is evicted",
    );
    assert_eq!(reassembler.buffered_len(), 0, "no partial remains buffered");

    let repeat_start = reassembler.expiry_sweep_checks();
    assert_eq!(
        purge(&mut reassembler, base + TIMEOUT),
        BTreeSet::new(),
        "a repeated purge evicts nothing",
    );
    assert_eq!(
        reassembler.expiry_sweep_checks() - repeat_start,
        0,
        "a repeated purge has no records left to inspect",
    );
}

#[test]
fn expiry_index_tracks_every_admission_and_removal_path() {
    let base = Instant::now();
    let mut reassembler = reassembler_with_caps(8, Some(4), Some(6));
    exercise_completion_and_ordering(&mut reassembler, base);
    exercise_cap_failures(&mut reassembler, base);
    exercise_churn(&mut reassembler, base);
}

/// Completion, duplicate suppression, and an ordering error keep the index in
/// step with the buffer map.
fn exercise_completion_and_ordering(reassembler: &mut Reassembler, now: Instant) {
    push_ok(reassembler, first(1), &[1, 2], now);
    let complete = push_and_index(reassembler, header(1, 1, true), &[3], now)
        .completed()
        .expect("fragment should complete the message");
    assert_eq!(
        complete.payload(),
        &[1, 2, 3],
        "the completed payload preserves fragment order",
    );

    push_ok(reassembler, first(1), &[1], now);
    let ordering_error = push_and_index(reassembler, header(1, 2, true), &[2], now)
        .rejected()
        .expect("fragment should be rejected");
    assert!(
        matches!(
            ordering_error,
            ReassemblyError::Fragment(FragmentError::IndexMismatch { .. })
        ),
        "the ordering failure must be an index mismatch",
    );

    push_ok(reassembler, first(2), &[1], now);
    push_ok(reassembler, first(2), &[9], now);
    assert_eq!(
        reassembler.buffered_len(),
        1,
        "the duplicate must not create another partial",
    );
    drop(
        push_and_index(reassembler, header(2, 1, true), &[2], now)
            .completed()
            .expect("fragment should complete the message"),
    );
}

/// Both cap-failure paths remove the partial and its deadline record.
fn exercise_cap_failures(reassembler: &mut Reassembler, now: Instant) {
    push_ok(reassembler, first(3), &[1, 2, 3, 4, 5], now);
    let size_error = push_and_index(reassembler, header(3, 1, true), &[6, 7, 8, 9], now)
        .rejected()
        .expect("fragment should be rejected");
    assert!(
        matches!(size_error, ReassemblyError::MessageTooLarge { .. }),
        "the per-message failure must be a size error",
    );

    push_ok(reassembler, first(4), &[1, 2, 3], now);
    push_ok(reassembler, first(5), &[4, 5, 6], now);
    let before = reassembler.buffered_len();
    let aggregate_error = push_and_index(reassembler, first(6), &[7], now)
        .rejected()
        .expect("fragment should be rejected");
    assert!(
        matches!(
            aggregate_error,
            ReassemblyError::AggregateBufferCapExceeded { .. }
        ),
        "the failure must be an aggregate cap breach",
    );
    assert_eq!(
        reassembler.buffered_len(),
        before,
        "a rejected first fragment must not be inserted",
    );

    let append_error = push_and_index(reassembler, header(4, 1, false), &[7, 8, 9], now)
        .rejected()
        .expect("fragment should be rejected");
    assert!(
        matches!(
            append_error,
            ReassemblyError::AggregateBufferCapExceeded { .. }
        ),
        "the append failure must be an aggregate cap breach",
    );
}

/// Completion, expiry, and id reuse over many cycles in a small id space.
fn exercise_churn(reassembler: &mut Reassembler, base: Instant) {
    let mut now = base;
    for message_id in [1_u64, 2, 3].into_iter().cycle().take(32) {
        now = now
            .checked_add(Duration::from_secs(1))
            .expect("clock advances");
        push_ok(reassembler, first(message_id), &[1], now);
        drop(
            push_and_index(reassembler, header(message_id, 1, true), &[2], now)
                .completed()
                .expect("fragment should complete the message"),
        );
        push_ok(reassembler, first(message_id + 10), &[3], now);
        drop(purge(reassembler, now + TIMEOUT));
    }
}

/// Release builds must still index partials and evict them on expiry.
///
/// The index mutations deliberately live outside `debug_assert!`, whose
/// argument is compiled out when `debug_assertions` is off. This test only
/// runs in a release-profile test build and fails if a mutation regresses
/// into a debug-only assertion.
#[cfg(not(debug_assertions))]
#[test]
fn expiry_survives_disabled_debug_assertions() {
    let base = Instant::now();
    let mut reassembler = reassembler_with_caps(16, None, None);
    push_ok(&mut reassembler, first(12), &[1], base);

    assert_eq!(
        purge(&mut reassembler, base + TIMEOUT),
        BTreeSet::from([12]),
        "release builds must evict an expired partial",
    );
    assert_eq!(
        reassembler.buffered_bytes(),
        0,
        "release builds must release the evicted bytes",
    );
}
