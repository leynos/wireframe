//! Expiry-sweep and continuation-abort refusal tests (issue #991).
//!
//! These reproduce the documented combined example with small real buffers:
//! one expired buffered partial, two live partials and one expired streaming
//! partial. The refusal must preserve the post-sweep state, free the offending
//! partial, and report the deferred streaming identity exactly once.

use std::time::{Duration, Instant};

use crate::message_assembler::{
    EnvelopeRouting,
    FirstFrameInput,
    MessageAssemblyError,
    MessageAssemblyState,
    MessageKey,
    StreamingAssemblyId,
    accounting::BufferedSnapshot,
    test_helpers::{continuation_header_untracked, first_header, submit_first_at},
};

include!("../../tests/support/non_zero.rs");

/// Build the documented expiry scenario: one expired ten-byte buffered
/// partial, two live eight-byte partials, and one expired streaming partial.
fn expiry_scenario(
    now: Instant,
    live_at: Instant,
    timeout: Duration,
) -> (MessageAssemblyState, StreamingAssemblyId) {
    let mut state = MessageAssemblyState::with_budgets(nz!(1024), timeout, Some(nz!(218)), None);
    submit_first_at(&mut state, 1, b"0123456789", now).expect("expired partial admitted");
    submit_first_at(&mut state, 2, b"abcdefgh", live_at).expect("live partial admitted");
    submit_first_at(&mut state, 3, b"ijklmnop", live_at).expect("live partial admitted");

    let header = first_header(4, 0, false);
    let input = FirstFrameInput::new(&header, EnvelopeRouting::default(), vec![], b"")
        .expect("streaming first frame matches its header");
    let streaming = state
        .accept_streaming_first_frame_at(input, now)
        .expect("expired streaming partial admitted");
    let id = streaming
        .assembly_id()
        .expect("multi-frame streaming message has an identity");
    (state, id)
}

/// Assert the sweep leaves the two live eight-byte partials and no streaming
/// state, returning the surviving key's control snapshot.
fn assert_post_sweep(
    control: &mut MessageAssemblyState,
    admission_at: Instant,
) -> BufferedSnapshot {
    control.purge_expired_at(admission_at);
    assert_eq!(
        control.total_charged_bytes(),
        144,
        "the sweep leaves the two live eight-byte partials"
    );
    assert_eq!(
        control.buffered_count(),
        2,
        "two live partials survive the sweep"
    );
    let snapshot = control.snapshot();
    assert!(
        snapshot.streaming.is_empty(),
        "the expired streaming partial is gone"
    );
    assert!(
        snapshot.deferred_evictions.is_empty(),
        "a reporting purge reports rather than defers"
    );
    snapshot
        .buffered
        .buffered
        .iter()
        .find(|entry| entry.key == MessageKey(3))
        .expect("the control retains the surviving key")
        .clone()
}

/// Assert the continuation abort left only the other live partial's charge and
/// that the survivor is identical to its post-sweep control.
fn assert_aborted_state(
    state: &MessageAssemblyState,
    streaming_id: StreamingAssemblyId,
    control_survivor: &BufferedSnapshot,
) {
    let snapshot = state.snapshot();
    assert_eq!(
        snapshot.buffered.buffered.len(),
        1,
        "only the other live partial remains"
    );
    let survivor = snapshot.buffered.buffered.first().expect("one survivor");
    assert_eq!(
        survivor, control_survivor,
        "the survivor must match the post-sweep control exactly"
    );
    assert_eq!(
        snapshot.buffered.payload_bytes, 8,
        "the survivor keeps its body"
    );
    assert_eq!(
        snapshot.buffered.charged_bytes,
        Some(72),
        "the survivor keeps its charge"
    );
    assert_eq!(
        snapshot.buffered.deadline_records, 1,
        "the survivor keeps its deadline"
    );
    assert!(
        snapshot.streaming.is_empty(),
        "the expired streaming partial is gone"
    );
    assert_eq!(
        snapshot.deferred_evictions,
        vec![streaming_id],
        "the sweep defers the streaming identity once"
    );
}

/// Assert the deferred streaming identity is reported exactly once.
fn assert_deferred_reported_once(
    state: &mut MessageAssemblyState,
    admission_at: Instant,
    streaming_id: StreamingAssemblyId,
) {
    let purged = state.purge_expired_at(admission_at);
    assert!(
        purged.buffered().is_empty(),
        "no buffered assembly expires on the next sweep"
    );
    assert_eq!(
        purged.streaming(),
        [streaming_id].as_slice(),
        "the deferred identity is reported exactly once"
    );
    assert!(
        state.purge_expired_at(admission_at).is_empty(),
        "the identity is not reported twice"
    );
}

/// The documented expiry and continuation-abort example.
///
/// The admission sweep leaves the two live eight-byte partials, charging 144.
/// A 75-byte continuation then reports 219 against the 218-byte limit and the
/// abort leaves the surviving partial's charge of 72. The streaming identity
/// evicted by the sweep is deferred and reported exactly once.
#[test]
fn expiry_and_continuation_abort_match_the_documented_example() {
    let timeout = Duration::from_secs(30);
    let now = Instant::now();
    let live_at = now + Duration::from_secs(1);
    let admission_at = now + timeout;

    let (mut state, streaming_id) = expiry_scenario(now, live_at, timeout);
    let (mut control, control_streaming_id) = expiry_scenario(now, live_at, timeout);
    assert_eq!(
        streaming_id, control_streaming_id,
        "both scenarios register the same streaming identity"
    );

    let control_survivor = assert_post_sweep(&mut control, admission_at);

    let before = state.snapshot();
    assert_eq!(
        before.buffered.charged_bytes,
        Some(218),
        "the pre-admission ledger exactly fills the connection budget"
    );
    assert_eq!(
        before.streaming.len(),
        1,
        "the streaming partial is live before admission"
    );
    let live_streaming = before.streaming.first().expect("one streaming partial");
    assert_eq!(
        live_streaming.key,
        MessageKey(4),
        "the streaming key is retained"
    );
    assert_eq!(
        live_streaming.id, streaming_id,
        "the streaming identity matches the admitted partial"
    );

    let err = state
        .accept_continuation_frame_at(
            &continuation_header_untracked(2, 75, false),
            &[0u8; 75],
            admission_at,
        )
        .expect_err("the 75-byte continuation exceeds the connection budget");
    assert_eq!(
        err,
        MessageAssemblyError::ConnectionBudgetExceeded {
            key: MessageKey(2),
            attempted: 219,
            limit: nz!(218),
        },
        "the refusal reports the post-sweep charge plus the continuation"
    );

    assert_aborted_state(&state, streaming_id, &control_survivor);
    assert_deferred_reported_once(&mut state, admission_at, streaming_id);
}
