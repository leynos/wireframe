//! Shared layout-budget accounting for retained message partials.

use std::{
    num::NonZeroUsize,
    time::{Duration, Instant},
};

use super::{
    AggregateBudgets,
    ContinuationFrameHeader,
    EnvelopeRouting,
    FirstFrameHeader,
    FirstFrameInput,
    MessageAssemblyError,
    MessageAssemblyState,
    MessageKey,
};
use crate::layout::{LayoutBudget, LayoutError};

/// Build a non-zero layout or message limit.
fn limit(value: usize) -> NonZeroUsize {
    NonZeroUsize::new(value).expect("test limits are non-zero")
}

/// Create a state sharing `budget` with layout sessions.
fn state_with_budget(budget: LayoutBudget) -> MessageAssemblyState {
    MessageAssemblyState::with_budget_limits(
        limit(4096),
        Duration::from_secs(30),
        AggregateBudgets::default(),
        Some(budget),
    )
}

/// Retain a first frame at a fixed time with chosen metadata capacity.
fn start_partial_at(
    state: &mut MessageAssemblyState,
    key: MessageKey,
    (metadata, body): (Vec<u8>, &[u8]),
    now: Instant,
) -> Result<(), MessageAssemblyError> {
    let header = FirstFrameHeader {
        message_key: key,
        metadata_len: metadata.len(),
        body_len: body.len(),
        total_body_len: None,
        is_last: false,
    };
    let input = FirstFrameInput {
        header: &header,
        routing: EnvelopeRouting::default(),
        metadata,
        body,
    };
    state.accept_first_frame_at(input, now).map(|_| ())
}

#[test]
fn layout_and_message_assembly_compete_for_the_same_shared_budget() {
    let budget = LayoutBudget::new(limit(16), limit(1));
    let layout_reservation = budget.reserve(16, 0).expect("layout fills the byte budget");
    let mut state = state_with_budget(budget.clone());

    let error = start_partial_at(
        &mut state,
        MessageKey(1),
        (Vec::new(), b"partial"),
        Instant::now(),
    )
    .expect_err("layout's reservation leaves no bytes for assembly");
    assert!(matches!(
        error,
        MessageAssemblyError::SharedLayoutBudgetExceeded { key: MessageKey(1) }
    ));
    assert_eq!(state.buffered_count(), 0);

    drop(layout_reservation);
    start_partial_at(
        &mut state,
        MessageKey(1),
        (Vec::new(), b"partial"),
        Instant::now(),
    )
    .expect("assembly fits after the layout guard drops");
    assert!(matches!(budget.reserve(0, 1), Err(LayoutError::Limit)));
    let used = state
        .assemblies
        .shared_reserved_bytes_for(MessageKey(1))
        .expect("the partial keeps its shared reservation");
    assert!(matches!(
        budget.reserve(16 - used + 1, 0),
        Err(LayoutError::Limit)
    ));
}

#[test]
fn shared_accounting_tracks_metadata_and_body_capacity_across_growth() {
    let budget = LayoutBudget::new(limit(4096), limit(1));
    let mut state = state_with_budget(budget);
    let key = MessageKey(2);
    let mut metadata = Vec::with_capacity(32);
    metadata.push(0x01);
    let metadata_capacity = metadata.capacity();
    let now = Instant::now();

    start_partial_at(&mut state, key, (metadata, b"a"), now).expect("the first partial fits");
    assert_eq!(
        state
            .assemblies
            .shared_accounting_matches_live_capacity(key),
        Some(true),
        "the initial reservation includes metadata and body capacities"
    );

    let continuation = ContinuationFrameHeader {
        message_key: key,
        sequence: None,
        body_len: 12,
        is_last: false,
    };
    state
        .accept_continuation_frame_at(&continuation, b"bcdefghijklm", now)
        .expect("the continuation grows its capacity under the same reservation");
    assert_eq!(
        state
            .assemblies
            .shared_accounting_matches_live_capacity(key),
        Some(true),
        "the grown reservation matches the actual Vec capacities"
    );
    assert!(
        metadata_capacity > 1,
        "the test metadata has spare capacity"
    );
}

#[test]
fn rejected_continuation_releases_the_partial_reservation() {
    let budget = LayoutBudget::new(limit(16), limit(1));
    let mut state = state_with_budget(budget.clone());
    start_partial_at(
        &mut state,
        MessageKey(3),
        (Vec::new(), b"ab"),
        Instant::now(),
    )
    .expect("initial bytes fit");

    let continuation = ContinuationFrameHeader {
        message_key: MessageKey(3),
        sequence: None,
        body_len: 32,
        is_last: false,
    };
    let error = state
        .accept_continuation_frame(&continuation, &[0; 32])
        .expect_err("the shared byte budget refuses growth");
    assert!(matches!(
        error,
        MessageAssemblyError::SharedLayoutBudgetExceeded { key: MessageKey(3) }
    ));
    assert_eq!(state.buffered_count(), 0);
    assert!(
        budget.reserve(16, 1).is_ok(),
        "rejection releases the item and bytes"
    );
}

#[test]
fn completion_expiry_and_state_drop_release_shared_reservations() {
    let budget = LayoutBudget::new(limit(4096), limit(1));
    let now = Instant::now();
    let mut state = state_with_budget(budget.clone());
    start_partial_at(&mut state, MessageKey(4), (Vec::new(), b"a"), now).expect("the partial fits");

    let completion = ContinuationFrameHeader {
        message_key: MessageKey(4),
        sequence: None,
        body_len: 1,
        is_last: true,
    };
    assert!(
        state
            .accept_continuation_frame_at(&completion, b"b", now)
            .expect("the final continuation completes")
            .is_some()
    );
    assert!(
        budget.reserve(4096, 1).is_ok(),
        "completion releases the partial"
    );

    start_partial_at(&mut state, MessageKey(5), (Vec::new(), b"a"), now)
        .expect("the second partial fits");
    state.purge_expired_at(now + Duration::from_secs(31));
    assert_eq!(state.buffered_count(), 0);
    assert!(
        budget.reserve(4096, 1).is_ok(),
        "expiry releases the partial"
    );

    start_partial_at(&mut state, MessageKey(6), (Vec::new(), b"a"), now)
        .expect("the third partial fits");
    drop(state);
    assert!(
        budget.reserve(4096, 1).is_ok(),
        "dropping state releases partials"
    );
}
