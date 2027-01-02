//! Check shared storage charges for retained message assembly partials.
//! These tests exercise the assembler's `LayoutBudget` and `Reservation`
//! integration as buffers grow, are cloned and are released.

use std::{
    num::NonZeroUsize,
    time::{Duration, Instant},
};

use super::{
    AggregateBudgets,
    AssembledMessage,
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
        Some(Box::new(budget)),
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
        MessageAssemblyError::SharedMemoryBudgetExceeded { key: MessageKey(1) }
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
    let budget = LayoutBudget::new(limit(12), limit(1));
    let mut state = state_with_budget(budget.clone());
    start_partial_at(
        &mut state,
        MessageKey(3),
        (Vec::new(), b"abcd"),
        Instant::now(),
    )
    .expect("initial bytes fit");

    let continuation = ContinuationFrameHeader {
        message_key: MessageKey(3),
        sequence: None,
        body_len: 5,
        is_last: false,
    };
    let error = state
        .accept_continuation_frame(&continuation, b"efghi")
        .expect_err("the shared byte budget refuses the temporary old plus new buffers");
    assert!(matches!(
        error,
        MessageAssemblyError::SharedMemoryBudgetExceeded { key: MessageKey(3) }
    ));
    assert_eq!(state.buffered_count(), 0);
    assert!(
        budget.reserve(12, 1).is_ok(),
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
    let message = state
        .accept_continuation_frame_at(&completion, b"b", now)
        .expect("the final continuation completes")
        .expect("the complete message is returned");
    assert!(
        budget.reserve(4096, 1).is_err(),
        "the completed message keeps the partial's charge"
    );
    assert!(message.try_clone().is_err(), "only one view fits");
    let allocation = message.body().as_ptr();
    let body = message.into_body();
    assert_eq!(body.as_ref().as_ptr(), allocation);
    assert!(budget.reserve(4096, 0).is_err());
    assert!(budget.reserve(0, 1).is_err());
    drop(body);
    assert!(
        budget.reserve(4096, 1).is_ok(),
        "last owner releases the charge"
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

#[test]
fn single_frame_messages_share_and_release_their_budgeted_backing() {
    let budget = LayoutBudget::new(limit(16), limit(2));
    let mut state = state_with_budget(budget.clone());
    let key = MessageKey(7);
    let header = FirstFrameHeader {
        message_key: key,
        metadata_len: 1,
        body_len: 4,
        total_body_len: None,
        is_last: true,
    };
    let mut metadata = Vec::with_capacity(8);
    metadata.push(0x01);
    let message = state
        .accept_first_frame_at(
            FirstFrameInput {
                header: &header,
                routing: EnvelopeRouting::default(),
                metadata,
                body: b"data",
            },
            Instant::now(),
        )
        .expect("the shared budget admits the single frame")
        .expect("single frame completes");

    assert_eq!(message.metadata(), &[0x01]);
    assert_eq!(message.body(), b"data");
    assert!(
        budget.reserve(5, 0).is_err(),
        "metadata capacity and body are charged"
    );
    let clone = message.try_clone().expect("second view fits");
    assert!(message.try_clone().is_err());
    assert_eq!(message, clone, "budgeted clones compare by contents");
    assert_eq!(
        message,
        AssembledMessage::new(
            key,
            EnvelopeRouting::default(),
            vec![0x01],
            b"data".to_vec(),
        ),
        "budgeted and owned storage compare by contents"
    );
    let allocation = message.body().as_ptr();
    let body = message.into_body();
    assert_eq!(body.as_ref().as_ptr(), allocation);
    assert_eq!(body.as_ref(), clone.body());
    assert!(clone.try_clone().is_err());
    drop(body);
    let sibling = clone.try_clone().expect("dropping a view returns its item");
    let caller_body = clone.into_body();
    drop(sibling);
    assert_eq!(caller_body.as_ref().as_ptr(), allocation);
    assert_eq!(caller_body.as_ref(), b"data");
    assert!(budget.reserve(5, 0).is_err());
    assert!(budget.reserve(0, 2).is_err());
    drop(caller_body);
    assert!(budget.reserve(16, 2).is_ok());
}

#[test]
fn unbudgeted_body_extraction_preserves_move_semantics() {
    let original_body = vec![0x02, 0x03];
    let allocation = original_body.as_ptr();
    let message = AssembledMessage::new(
        MessageKey(10),
        EnvelopeRouting::default(),
        vec![0x01],
        original_body,
    );

    let sibling = message.try_clone().expect("direct message");
    assert_eq!(message, sibling);
    assert_eq!(sibling.into_body().as_ref(), [0x02, 0x03]);
    let extracted_body = message.into_body();
    assert_eq!(extracted_body.as_ref(), [0x02, 0x03]);
    assert_eq!(
        extracted_body.as_ref().as_ptr(),
        allocation,
        "unbudgeted extraction moves the Vec"
    );
}

#[test]
fn single_frame_refusal_happens_before_body_copy() {
    let budget = LayoutBudget::new(limit(4), limit(1));
    let occupied = budget.reserve(4, 0).expect("fill the shared byte limit");
    let mut state = state_with_budget(budget.clone());
    let key = MessageKey(8);
    let header = FirstFrameHeader {
        message_key: key,
        metadata_len: 0,
        body_len: 4,
        total_body_len: None,
        is_last: true,
    };
    let error = state
        .accept_first_frame_at(
            FirstFrameInput {
                header: &header,
                routing: EnvelopeRouting::default(),
                metadata: Vec::new(),
                body: b"data",
            },
            Instant::now(),
        )
        .expect_err("the shared reservation is checked before copying");
    assert!(matches!(
        error,
        MessageAssemblyError::SharedMemoryBudgetExceeded { key: MessageKey(8) }
    ));
    assert_eq!(state.buffered_count(), 0);
    drop(occupied);
    assert!(
        budget.reserve(4, 1).is_ok(),
        "refusal leaves no retained charge"
    );
}

/// Leave exactly enough room for both the original and replacement bodies.
fn growth_at_limit() -> (LayoutBudget, MessageAssemblyState, ContinuationFrameHeader) {
    let budget = LayoutBudget::new(limit(13), limit(1));
    let mut state = state_with_budget(budget.clone());
    let key = MessageKey(9);
    start_partial_at(&mut state, key, (Vec::new(), b"abcd"), Instant::now())
        .expect("the first body fits");
    assert_eq!(state.assemblies.shared_reserved_bytes_for(key), Some(4));

    let continuation = ContinuationFrameHeader {
        message_key: key,
        sequence: None,
        body_len: 5,
        is_last: false,
    };
    (budget, state, continuation)
}

#[test]
fn body_growth_reserves_the_peak_and_releases_old_capacity_after_replacement() {
    let (budget, mut state, continuation) = growth_at_limit();
    let key = continuation.message_key;
    state
        .accept_continuation_frame(&continuation, b"efghi")
        .expect("peak reservation admits old four plus new nine bytes");
    assert_eq!(state.assemblies.shared_reserved_bytes_for(key), Some(9));
    assert_eq!(
        state
            .assemblies
            .shared_accounting_matches_live_capacity(key),
        Some(true),
        "the old allocation charge is released after replacement"
    );
    assert!(
        budget.reserve(5, 0).is_err(),
        "the nine-byte body remains charged"
    );
}

#[test]
fn excess_replacement_capacity_discards_the_partial_and_both_charges() {
    let (budget, mut state, continuation) = growth_at_limit();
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
