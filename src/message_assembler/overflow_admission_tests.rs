//! First-frame admission at the accounting domain boundary.
//!
//! These tests seed the ledger with a synthetic full-domain use so an
//! unrepresentable charge is reachable without allocating an enormous buffer.
//! They verify that checked admission rejects the frame and leaves prior state
//! untouched, whether or not an aggregate budget is configured.

use std::{num::NonZeroUsize, time::Duration};

use bytebudget::ByteCount;
use rstest::rstest;

use super::{submit_first, unbounded_state};
use crate::message_assembler::{
    EnvelopeRouting,
    FirstFrameInput,
    MessageAssemblyError,
    MessageAssemblyState,
    MessageKey,
    test_helpers::{continuation_header, first_header},
};

/// Build a non-zero value from a test literal.
fn nz(value: usize) -> NonZeroUsize { NonZeroUsize::new(value).expect("test values are non-zero") }

/// With no configured budgets, an unrepresentable charged total must still be
/// rejected by first-frame admission rather than being accepted through the
/// ledger's saturated retained length.
#[test]
fn uncapped_first_frame_rejects_an_unrepresentable_charged_total() {
    let mut state = MessageAssemblyState::new(nz(1024), Duration::from_secs(30));
    state.seed_synthetic_retained_bytes(ByteCount::MAX);
    let before = (
        state.total_buffered_bytes(),
        state.total_charged_bytes(),
        state.buffered_count(),
    );

    let error = submit_first(&mut state, 1, &[0_u8], false)
        .expect_err("the charged total cannot be represented");

    assert_eq!(
        error,
        MessageAssemblyError::ConnectionBudgetExceeded {
            key: MessageKey(1),
            attempted: usize::MAX,
            limit: NonZeroUsize::MAX,
        },
        "an uncapped overflow reports the sentinel"
    );
    assert_eq!(
        (
            state.total_buffered_bytes(),
            state.total_charged_bytes(),
            state.buffered_count(),
        ),
        before,
        "a rejected first frame must not mutate accounting"
    );
}

/// A configured connection budget reports the overflow under its own limit and
/// still leaves prior accounting untouched.
#[test]
fn configured_first_frame_reports_overflow_with_its_limit() {
    let cap = nz(1024);
    let mut state =
        MessageAssemblyState::with_budgets(nz(1024), Duration::from_secs(30), Some(cap), None);
    state.seed_synthetic_retained_bytes(ByteCount::MAX);
    let header = first_header(2, 0, false);
    let input = FirstFrameInput::new(&header, EnvelopeRouting::default(), vec![], &[])
        .expect("header lengths match");

    let error = state
        .accept_first_frame(input)
        .expect_err("the charged total cannot be represented");

    assert_eq!(
        error,
        MessageAssemblyError::ConnectionBudgetExceeded {
            key: MessageKey(2),
            attempted: usize::MAX,
            limit: cap,
        },
        "a configured overflow reports the configured limit"
    );
    assert_eq!(
        state.buffered_count(),
        0,
        "a rejected first frame leaves no partial"
    );
}

/// A continuation whose prospective charge cannot be represented reports the
/// uncapped sentinel and frees the offending partial.
///
/// The synthetic seed replaces the ledger, so this asserts the partial's
/// removal and its index record rather than the seeded payload total.
#[rstest]
fn uncapped_continuation_rejects_an_unrepresentable_charged_total(
    #[from(unbounded_state)] mut state: MessageAssemblyState,
) {
    submit_first(&mut state, 3, &[1_u8], false).expect("the small first frame fits");
    state.seed_synthetic_retained_bytes(ByteCount::MAX);
    let continuation = continuation_header(3, 1, 1, false);

    let error = state
        .accept_continuation_frame(&continuation, &[2_u8])
        .expect_err("the charged total cannot be represented");

    assert_eq!(
        error,
        MessageAssemblyError::ConnectionBudgetExceeded {
            key: MessageKey(3),
            attempted: usize::MAX,
            limit: NonZeroUsize::MAX,
        },
        "an uncapped overflow reports the sentinel"
    );
    assert_eq!(
        state.buffered_count(),
        0,
        "the offending partial is released"
    );
    assert_eq!(
        state.indexed_deadlines(),
        0,
        "the released partial leaves no deadline record"
    );
}
