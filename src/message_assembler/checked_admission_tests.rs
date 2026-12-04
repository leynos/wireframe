//! State-level tests for checked aggregate admission (issue #991).
//!
//! The arithmetic cases in `budget_tests` prove the helpers directly. These
//! tests prove the state machine applies them: a seeded ledger makes an
//! unrepresentable total reachable without allocating buffers of that size,
//! and every refusal is compared against a ledger snapshot so a failed
//! admission cannot silently insert, charge, or retain anything.

use std::{
    num::NonZeroUsize,
    time::{Duration, Instant},
};

use rstest::rstest;

use crate::message_assembler::{
    MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES,
    MessageAssemblyError,
    MessageAssemblyState,
    MessageKey,
    test_helpers::{continuation_header, submit_first, submit_first_at},
};

include!("../../tests/support/non_zero.rs");

/// A refused first frame leaves the buffered ledger exactly as it was.
#[test]
fn refused_first_frame_leaves_the_ledger_unchanged() {
    let mut state = MessageAssemblyState::with_budgets(
        nz!(1024),
        Duration::from_secs(30),
        Some(nz!(MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES + 4)),
        None,
    );
    submit_first(&mut state, 1, b"abcd", false).expect("exact-fit assembly admitted");
    let before = state.ledger_snapshot();

    let err =
        submit_first(&mut state, 2, b"abcde", false).expect_err("one entry too many is refused");
    assert_eq!(
        err,
        MessageAssemblyError::ConnectionBudgetExceeded {
            key: MessageKey(2),
            attempted: 2 * MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES + 9,
            limit: nz!(MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES + 4),
        },
        "the refusal reports the charged total that would have been retained"
    );
    assert_eq!(
        state.ledger_snapshot(),
        before,
        "a refused first frame must not change the ledger"
    );
}

/// A charged total equal to `usize::MAX` is admitted by every configured
/// dimension.
#[rstest]
#[case::connection(Some(NonZeroUsize::MAX), None)]
#[case::in_flight(None, Some(NonZeroUsize::MAX))]
#[case::both(Some(NonZeroUsize::MAX), Some(NonZeroUsize::MAX))]
fn first_frame_equal_to_a_max_budget_is_admitted(
    #[case] connection: Option<NonZeroUsize>,
    #[case] in_flight: Option<NonZeroUsize>,
) {
    let mut state = MessageAssemblyState::with_budgets(
        nz!(1024),
        Duration::from_secs(30),
        connection,
        in_flight,
    );
    state.seed_buffered_payload_bytes(usize::MAX - MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES);
    submit_first(&mut state, 1, b"", false)
        .expect("a charged total equal to usize::MAX is admitted");
    assert_eq!(
        state.total_charged_bytes(),
        usize::MAX,
        "the total reaches the limit exactly"
    );
    assert_eq!(
        state.buffered_count(),
        1,
        "the admission retains one partial"
    );
}

/// Without an aggregate budget, an unrepresentable total still fails closed.
#[test]
fn seeded_unrepresentable_ledger_is_refused_without_budgets() {
    let mut state = MessageAssemblyState::new(nz!(1024), Duration::from_secs(30));
    state.seed_buffered_payload_bytes(usize::MAX - 1);
    let before = state.ledger_snapshot();

    let err = submit_first(&mut state, 1, b"", false)
        .expect_err("an unrepresentable charged total is refused without budgets");
    assert_eq!(
        err,
        MessageAssemblyError::ConnectionBudgetExceeded {
            key: MessageKey(1),
            attempted: usize::MAX,
            limit: NonZeroUsize::MAX,
        },
        "no-budget overflow fails closed against the maximum limit"
    );
    assert_eq!(
        state.ledger_snapshot(),
        before,
        "the refused admission inserts nothing"
    );
}

/// An unrepresentable total is refused, not saturated into a maximum
/// connection budget.
#[test]
fn seeded_unrepresentable_ledger_is_refused_with_a_max_connection_budget() {
    let mut state = MessageAssemblyState::with_budgets(
        nz!(1024),
        Duration::from_secs(30),
        Some(NonZeroUsize::MAX),
        None,
    );
    state.seed_buffered_payload_bytes(usize::MAX - 1);

    let err = submit_first(&mut state, 1, b"", false)
        .expect_err("an unrepresentable total is refused at the maximum limit");
    assert_eq!(
        err,
        MessageAssemblyError::ConnectionBudgetExceeded {
            key: MessageKey(1),
            attempted: usize::MAX,
            limit: NonZeroUsize::MAX,
        },
        "overflow must not saturate into equality with the limit"
    );
    assert_eq!(state.buffered_count(), 0, "no partial is inserted");
}

/// An unrepresentable total is refused by the in-flight dimension too.
#[test]
fn seeded_unrepresentable_ledger_is_refused_with_a_max_in_flight_budget() {
    let mut state = MessageAssemblyState::with_budgets(
        nz!(1024),
        Duration::from_secs(30),
        None,
        Some(NonZeroUsize::MAX),
    );
    state.seed_buffered_payload_bytes(usize::MAX - 1);

    let err = submit_first(&mut state, 1, b"", false)
        .expect_err("an unrepresentable total is refused at the maximum limit");
    assert_eq!(
        err,
        MessageAssemblyError::InFlightBudgetExceeded {
            key: MessageKey(1),
            attempted: usize::MAX,
            limit: NonZeroUsize::MAX,
        },
        "the in-flight dimension reports the overflow"
    );
    assert_eq!(state.buffered_count(), 0, "no partial is inserted");
}

/// A refused admission is transactional relative to the post-sweep state.
///
/// Admission sweeps expired assemblies before it decides. The refusal must
/// therefore preserve the state after that sweep, not roll it back to the
/// pre-sweep state.
#[test]
fn refusal_is_transactional_relative_to_the_post_sweep_state() {
    let timeout = Duration::from_secs(30);
    let now = Instant::now();
    let admission_at = now + timeout;
    let second_start = now + Duration::from_secs(1);

    let mut state = MessageAssemblyState::new(nz!(1024), timeout);
    submit_first_at(&mut state, 1, b"old", now).expect("expired assembly admitted");
    submit_first_at(&mut state, 2, b"live", second_start).expect("live assembly admitted");
    state.seed_buffered_payload_bytes(usize::MAX - 1);

    let mut control = MessageAssemblyState::new(nz!(1024), timeout);
    submit_first_at(&mut control, 1, b"old", now).expect("control assembly admitted");
    submit_first_at(&mut control, 2, b"live", second_start).expect("control assembly admitted");
    control.seed_buffered_payload_bytes(usize::MAX - 1);
    control.purge_expired_at(admission_at);

    let err = submit_first_at(&mut state, 3, b"", admission_at)
        .expect_err("the seeded ledger refuses a new assembly");
    assert_eq!(
        err,
        MessageAssemblyError::ConnectionBudgetExceeded {
            key: MessageKey(3),
            attempted: usize::MAX,
            limit: NonZeroUsize::MAX,
        },
        "the refusal reports an overflow, not a budget comparison"
    );
    assert_eq!(
        state.ledger_snapshot(),
        control.ledger_snapshot(),
        "a refusal preserves the post-sweep state, including the purge it performed"
    );
}

/// A continuation that overflows the aggregate total frees its assembly.
///
/// This keeps the documented continuation-abort behaviour: admission errors
/// remove the partial so a peer cannot leave an unaccountable entry behind.
#[test]
fn continuation_overflow_frees_the_assembly() {
    let mut state = MessageAssemblyState::new(nz!(1024), Duration::from_secs(30));
    submit_first(&mut state, 1, b"abcd", false).expect("assembly admitted");
    state.seed_buffered_payload_bytes(usize::MAX);

    let err = state
        .accept_continuation_frame(&continuation_header(1, 1, 2, true), b"ef")
        .expect_err("the seeded ledger cannot represent the continuation charge");
    assert_eq!(
        err,
        MessageAssemblyError::ConnectionBudgetExceeded {
            key: MessageKey(1),
            attempted: usize::MAX,
            limit: NonZeroUsize::MAX,
        },
        "the continuation reports the aggregate overflow"
    );
    assert_eq!(
        state.buffered_count(),
        0,
        "the refused continuation frees the assembly"
    );
    assert_eq!(
        state.indexed_deadlines(),
        0,
        "the deadline record is released"
    );
}
