//! Check charged message body growth and its shared-budget rollback.

use std::time::{Duration, Instant};

use rstest::rstest;

use super::{
    AggregateBudgets,
    ContinuationFrameHeader,
    EnvelopeRouting,
    FirstFrameHeader,
    FirstFrameInput,
    MessageAssemblyError,
    MessageAssemblyState,
    MessageKey,
    limit,
    start_partial_at,
    state_with_budget,
};
use crate::layout::LayoutBudget;

/// Start a partial body and prepare a continuation of the selected length.
fn growth_at_limit(
    bytes: usize,
    continuation_len: usize,
) -> (LayoutBudget, MessageAssemblyState, ContinuationFrameHeader) {
    let budget = LayoutBudget::new(limit(bytes), limit(1));
    let mut state = state_with_budget(budget.clone());
    let key = MessageKey(9);
    start_partial_at(&mut state, key, (Vec::new(), b"abcd"), Instant::now())
        .expect("the first body fits");
    let continuation = ContinuationFrameHeader {
        message_key: key,
        sequence: None,
        body_len: continuation_len,
        is_last: false,
    };
    (budget, state, continuation)
}

#[test]
fn body_growth_reserves_peak_and_releases_old_capacity_after_drop() {
    let (budget, mut state, continuation) = growth_at_limit(13, 5);
    let key = continuation.message_key;
    state
        .accept_continuation_frame(&continuation, b"efghi")
        .expect("peak reservation admits old four plus new nine bytes");
    assert_eq!(state.assemblies.shared_reserved_bytes_for(key), Some(9));
    assert_eq!(
        state
            .assemblies
            .shared_accounting_matches_live_capacity(key),
        Some(true)
    );
    assert!(budget.reserve(5, 0).is_err());
}

#[test]
fn tight_budget_falls_back_to_exact_size_replacement() {
    let (budget, mut state, continuation) = growth_at_limit(9, 1);
    let key = continuation.message_key;
    state
        .accept_continuation_frame(&continuation, b"e")
        .expect("exact replacement fits when growth headroom does not");
    let partial = state
        .assemblies
        .get_mut(key)
        .expect("partial remains active");
    assert_eq!(partial.body().len(), 5);
    assert_eq!(partial.shared_reserved_bytes(), Some(5));
    assert_eq!(partial.backing_capacity_bytes(), Some(5));
    assert!(budget.reserve(4, 0).is_ok());
    assert!(budget.reserve(5, 0).is_err());
}

#[test]
fn excess_replacement_capacity_discards_partial_and_both_charges() {
    let (budget, mut state, continuation) = growth_at_limit(13, 5);
    state
        .assemblies
        .get_mut(continuation.message_key)
        .expect("live partial")
        .extra_capacity = 1;
    assert!(matches!(
        state.accept_continuation_frame(&continuation, b"efghi"),
        Err(MessageAssemblyError::BufferAllocationFailed { key: MessageKey(9) })
    ));
    assert_eq!(state.buffered_count(), 0);
    assert!(budget.reserve(13, 1).is_ok());
}

#[rstest]
#[case::geometric(16_384, false)]
#[case::one_exact_fallback(3_071, true)]
fn many_tiny_continuations_use_logarithmic_replacements(
    #[case] bytes: usize,
    #[case] expects_refusal: bool,
) {
    let budget = LayoutBudget::new(limit(bytes), limit(1));
    let mut state = state_with_budget(budget.clone());
    let key = MessageKey(11);
    start_partial_at(&mut state, key, (Vec::new(), b"x"), Instant::now())
        .expect("initial body fits");
    let continuation = ContinuationFrameHeader {
        message_key: key,
        sequence: None,
        body_len: 1,
        is_last: false,
    };
    for _ in 0..1024 {
        state
            .accept_continuation_frame(&continuation, b"x")
            .expect("growth fits with at most one exact fallback");
    }
    let partial = state
        .assemblies
        .get_mut(key)
        .expect("partial remains active");
    assert_eq!(partial.body().len(), 1025);
    assert!(partial.replacement_allocations() <= 12);
    assert_eq!(
        partial.shared_reserved_bytes(),
        partial.backing_capacity_bytes()
    );
    let result = state.accept_continuation_frame(&continuation, b"x");
    if expects_refusal {
        // 1,025 + 1,026 fits, but another exact copy would defeat amortization.
        assert!(matches!(
            result,
            Err(MessageAssemblyError::SharedMemoryBudgetExceeded {
                key: MessageKey(11)
            })
        ));
        assert_eq!(state.buffered_count(), 0);
        assert!(budget.reserve(bytes, 1).is_ok());
    } else {
        result.expect("spare capacity admits the next continuation");
    }
}

#[rstest]
#[case::metadata_and_message_limit(8, None)]
#[case::declared_body_limit(32, Some(7))]
fn geometric_capacity_stops_at_body_limit(#[case] maximum: usize, #[case] declared: Option<usize>) {
    let budget = LayoutBudget::new(limit(32), limit(1));
    let mut state = MessageAssemblyState::with_budget_limits(
        limit(maximum),
        Duration::from_secs(30),
        AggregateBudgets::default(),
        Some(Box::new(budget)),
    );
    let header = FirstFrameHeader {
        message_key: MessageKey(12),
        metadata_len: 1,
        body_len: 2,
        total_body_len: declared,
        is_last: false,
    };
    state
        .accept_first_frame_at(
            FirstFrameInput {
                header: &header,
                routing: EnvelopeRouting::default(),
                metadata: vec![0],
                body: b"ab",
            },
            Instant::now(),
        )
        .expect("initial body fits");
    for bytes in [b"cde".as_slice(), b"f"] {
        let continuation = ContinuationFrameHeader {
            message_key: MessageKey(12),
            sequence: None,
            body_len: bytes.len(),
            is_last: false,
        };
        state
            .accept_continuation_frame(&continuation, bytes)
            .expect("continuation fits the message limit");
    }
    let partial = state
        .assemblies
        .get_mut(MessageKey(12))
        .expect("partial remains active");
    assert_eq!(partial.body().len(), 6);
    assert_eq!(partial.backing_capacity_bytes(), Some(8));
}
