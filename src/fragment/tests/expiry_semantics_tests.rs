//! Expiry-semantics regression tests for the indexed fragment reassembler.
//!
//! The ordered index must preserve the inclusive timeout boundary, first-
//! fragment anchoring, selective byte release, and the behaviour of unusual
//! clock readings that the previous full-map scan provided.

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
    reassembler_with_timeout,
};

#[test]
fn expiry_starts_at_the_inclusive_timeout_boundary() {
    let base = Instant::now();
    let mut reassembler = reassembler_with_caps(16, None, None);
    push_ok(&mut reassembler, first(7), &[1], base);

    let just_before = base + TIMEOUT.saturating_sub(Duration::from_nanos(1));
    assert_eq!(
        purge(&mut reassembler, just_before),
        BTreeSet::new(),
        "nothing expires before the boundary",
    );
    assert_eq!(
        purge(&mut reassembler, base + TIMEOUT),
        BTreeSet::from([7]),
        "the timeout boundary itself is expired",
    );
    assert_eq!(
        purge(&mut reassembler, base + TIMEOUT),
        BTreeSet::new(),
        "a repeated sweep evicts nothing",
    );
    assert_eq!(
        reassembler.buffered_bytes(),
        0,
        "the evicted payload bytes are released",
    );
}

#[test]
fn continuation_does_not_extend_the_first_fragment_deadline() {
    let base = Instant::now();
    let mut reassembler = reassembler_with_caps(16, None, None);
    push_ok(&mut reassembler, first(8), &[1], base);
    push_ok(
        &mut reassembler,
        header(8, 1, false),
        &[2],
        base + Duration::from_secs(20),
    );

    assert_eq!(
        purge(&mut reassembler, base + TIMEOUT),
        BTreeSet::from([8]),
        "expiry is anchored at the first fragment",
    );
}

/// How the first series for an identity left the buffer map.
#[derive(Clone, Copy, Debug)]
enum FirstSeriesEnd {
    /// A final fragment completed the message.
    Complete,
    /// An out-of-order fragment rejected the partial.
    Reject,
}

#[rstest]
#[case::completed(FirstSeriesEnd::Complete)]
#[case::rejected(FirstSeriesEnd::Reject)]
fn reused_ids_take_the_new_start_time(#[case] ending: FirstSeriesEnd) {
    let base = Instant::now();
    let mut reassembler = reassembler_with_caps(16, None, None);
    push_ok(&mut reassembler, first(9), &[1], base);
    match ending {
        FirstSeriesEnd::Complete => drop(
            push_and_index(&mut reassembler, header(9, 1, true), &[2], base)
                .completed()
                .expect("fragment should complete the message"),
        ),
        FirstSeriesEnd::Reject => {
            push_and_index(&mut reassembler, header(9, 2, true), &[2], base)
                .rejected()
                .expect("fragment should be rejected");
        }
    }

    let restarted = base + Duration::from_secs(5);
    push_ok(&mut reassembler, first(9), &[1], restarted);
    assert_eq!(
        purge(&mut reassembler, base + TIMEOUT),
        BTreeSet::new(),
        "the earlier series left no deadline behind",
    );
    assert_eq!(
        purge(&mut reassembler, restarted + TIMEOUT),
        BTreeSet::from([9]),
        "the reused identity expires on its new deadline",
    );
}

#[test]
fn purge_follows_start_times_not_insertion_order() {
    let base = Instant::now();
    let mut reassembler = reassembler_with_caps(16, None, None);
    push_ok(
        &mut reassembler,
        first(20),
        &[1],
        base + Duration::from_secs(10),
    );
    push_ok(&mut reassembler, first(21), &[1], base);

    assert_eq!(
        purge(&mut reassembler, base + TIMEOUT),
        BTreeSet::from([21]),
        "the earlier start expires first despite arriving second",
    );
    assert_eq!(
        purge(&mut reassembler, base + Duration::from_secs(10) + TIMEOUT),
        BTreeSet::from([20]),
        "the later start expires on its own deadline",
    );
}

#[test]
fn equal_start_times_are_evicted_in_one_sweep() {
    let base = Instant::now();
    let mut reassembler = reassembler_with_caps(16, None, None);
    push_ok(&mut reassembler, first(9), &[1], base);
    push_ok(&mut reassembler, first(3), &[1], base);

    assert_eq!(
        purge(&mut reassembler, base + TIMEOUT),
        BTreeSet::from([3, 9]),
        "both series share one deadline",
    );
    assert_eq!(reassembler.buffered_len(), 0, "no partial remains buffered");
}

#[test]
fn backward_clock_readings_keep_partials_alive() {
    let start = Instant::now();
    let mut reassembler = reassembler_with_caps(16, None, None);
    let first_seen = start + Duration::from_secs(5);
    push_ok(&mut reassembler, first(11), &[1], first_seen);

    assert_eq!(
        purge(&mut reassembler, start),
        BTreeSet::new(),
        "a backwards reading cannot expire a partial",
    );
    assert_eq!(
        reassembler.buffered_len(),
        1,
        "the partial remains buffered",
    );
}

/// A zero timeout is intentionally pinned: the saturated age of any buffered
/// partial is at least zero, so the next push's implicit purge evicts it.
/// Production configurations use a non-zero timeout.
#[test]
fn zero_timeout_expires_every_existing_partial_on_the_next_push() {
    let base = Instant::now();
    let mut reassembler = reassembler_with_timeout(Duration::ZERO);
    push_ok(&mut reassembler, first(1), &[], base);
    assert_eq!(
        reassembler.buffered_len(),
        1,
        "the first partial is buffered",
    );

    push_ok(&mut reassembler, first(2), &[], base);
    assert_eq!(
        reassembler.buffered_len(),
        1,
        "only the newly pushed partial remains",
    );
    assert_eq!(
        purge(&mut reassembler, base),
        BTreeSet::from([2]),
        "the remaining partial expires immediately",
    );
    assert_eq!(reassembler.buffered_len(), 0, "no partial remains buffered");
}

#[test]
fn maximum_timeout_never_expires_within_a_real_clock_span() {
    let base = Instant::now();
    let mut reassembler = reassembler_with_timeout(Duration::MAX);
    push_ok(&mut reassembler, first(12), &[1], base);

    assert_eq!(
        purge(&mut reassembler, base + Duration::from_secs(3600)),
        BTreeSet::new(),
        "a maximum timeout outlives any real clock span",
    );
    assert_eq!(
        reassembler.buffered_len(),
        1,
        "the partial remains buffered",
    );
}

#[test]
fn implicit_purge_before_admission_frees_a_concurrent_slot() {
    let base = Instant::now();
    let mut reassembler = reassembler_with_caps(16, Some(1), None);
    push_ok(&mut reassembler, first(13), &[1], base);

    push_ok(&mut reassembler, first(14), &[1], base + TIMEOUT);
    assert_eq!(
        reassembler.buffered_len(),
        1,
        "only the newly admitted partial remains",
    );
    assert_eq!(
        purge(&mut reassembler, base + TIMEOUT + TIMEOUT),
        BTreeSet::from([14]),
        "the newly admitted partial expires on its own deadline",
    );
}

#[test]
fn selective_purge_releases_only_the_expired_bytes() {
    let base = Instant::now();
    let mut reassembler = reassembler_with_caps(16, None, Some(10));
    push_ok(&mut reassembler, first(15), &[1, 2, 3, 4], base);
    push_ok(
        &mut reassembler,
        first(16),
        &[5, 6, 7],
        base + Duration::from_secs(10),
    );

    assert_eq!(
        purge(&mut reassembler, base + TIMEOUT),
        BTreeSet::from([15]),
        "only the earlier series expires",
    );
    assert_eq!(
        reassembler.buffered_bytes(),
        3,
        "only expired bytes are released",
    );

    push_ok(&mut reassembler, first(17), &[8_u8; 7], base + TIMEOUT);
    assert_eq!(
        reassembler.buffered_bytes(),
        10,
        "the aggregate cap is filled exactly",
    );
}
