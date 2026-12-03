//! Expiry enforcement and reporting for streaming assemblies.
//!
//! A streaming eviction is not just bookkeeping: a handler is waiting on a body
//! that will never complete, and only the connection loop can fail it. These
//! tests pin that admission enforces the timeout for streaming partials, that
//! an expired continuation is rejected, and that the evicted identity is
//! reported exactly once by the next reporting purge.

use super::*;
use crate::message_assembler::MessageSeriesError;

#[test]
fn expiry_reports_streaming_keys_separately() {
    let mut state = state_with_limit(1024);
    let key = MessageKey(8);
    let start = Instant::now();
    admit_first(&mut state, &first_header(8, 4, None, false), b"aaaa", start);

    let early = state.purge_expired_detailed_at(start + Duration::from_secs(30));
    assert!(
        early.streaming().is_empty(),
        "the assembly has not expired yet"
    );
    assert!(state.is_streaming_key(key));

    let late = state.purge_expired_detailed_at(start + TIMEOUT + Duration::from_secs(1));
    assert_eq!(
        reported_keys(late.streaming()),
        [key],
        "the expiry is reported for the assembly that expired"
    );
    assert!(
        late.buffered().is_empty(),
        "no buffered assembly was evicted"
    );
    assert_eq!(state.streaming_count(), 0);
}

#[test]
fn the_reporting_purge_returns_every_eviction_once() {
    let mut state = state_with_limit(1024);
    let start = Instant::now();
    let streaming = first_header(1, 0, None, false);
    admit_first(&mut state, &streaming, b"", start);
    let buffered_header = first_header(2, 2, None, false);
    let buffered = FirstFrameInput::new(
        &buffered_header,
        EnvelopeRouting::default(),
        Vec::new(),
        b"xy",
    )
    .expect("valid buffered first frame");
    state
        .accept_first_frame_at(buffered, start)
        .expect("buffered first frame admitted");

    let evicted = state.purge_expired_at(start + TIMEOUT + Duration::from_secs(1));
    assert_eq!(
        evicted.buffered(),
        &[MessageKey(2)][..],
        "the buffered eviction is reported"
    );
    assert_eq!(
        reported_keys(evicted.streaming()),
        [MessageKey(1)],
        "the streaming eviction is reported by the same sweep"
    );
    assert!(
        state
            .purge_expired_at(start + TIMEOUT + Duration::from_secs(1))
            .is_empty(),
        "a reported eviction is not reported twice"
    );
}

#[test]
fn admission_enforces_streaming_expiry_and_defers_the_notification() {
    let mut state = state_with_limit(1024);
    let start = Instant::now();
    admit_first(
        &mut state,
        &first_header(1, 4, Some(8), false),
        b"abcd",
        start,
    );

    // Admitting an unrelated message after the timeout purges the stalled one,
    // so an expired partial cannot hold state or a cap slot past its deadline.
    let later = start + TIMEOUT + Duration::from_secs(1);
    let unrelated = first_header(3, 2, Some(4), false);
    let input = FirstFrameInput::new(&unrelated, EnvelopeRouting::default(), Vec::new(), b"xy")
        .expect("valid buffered first frame");
    state
        .accept_first_frame_at(input, later)
        .expect("buffered admission succeeds");
    assert!(
        !state.is_streaming_key(MessageKey(1)),
        "admission enforces the timeout for streaming partials"
    );

    let reported = state.purge_expired_detailed_at(later);
    assert_eq!(
        reported_keys(reported.streaming()),
        [MessageKey(1)],
        "the deferred identity is reported by the next purge"
    );
    assert!(
        state
            .purge_expired_detailed_at(later)
            .streaming()
            .is_empty(),
        "a deferred eviction is reported once"
    );
}

/// A continuation past the deadline must not complete an expired partial.
///
/// The connection loop purges at the start of a step and can then wait for a
/// frame, so a deadline may pass during that wait. Admission re-checks expiry,
/// which is the same sequence a late frame sees.
#[test]
fn an_expired_streaming_continuation_is_rejected() {
    let mut state = state_with_limit(1024);
    let start = Instant::now();
    admit_first(
        &mut state,
        &first_header(1, 4, Some(8), false),
        b"abcd",
        start,
    );

    let later = start + TIMEOUT + Duration::from_secs(1);
    let failure = state
        .accept_streaming_continuation_at(&continuation_header(1, 1, 4, true), b"efgh", later)
        .expect_err("an expired partial must not accept a continuation");
    assert!(
        matches!(
            failure.source_error(),
            MessageAssemblyError::Series(MessageSeriesError::MissingFirstFrame { .. })
        ),
        "the expired partial is gone, so the continuation is missing its first frame"
    );
    assert!(failure.is_terminal(), "the handler's stream must be closed");
    assert!(
        failure.is_expired(),
        "the failure must report the expiry outcome, not a protocol violation"
    );
    assert!(!state.is_streaming_key(MessageKey(1)));

    let reported = state.purge_expired_detailed_at(later);
    assert_eq!(
        reported_keys(reported.streaming()),
        [MessageKey(1)],
        "the eviction is still reported once"
    );
}

#[test]
fn an_expired_streaming_key_can_be_reused_at_admission() {
    let mut state = state_with_limit(1024);
    let start = Instant::now();
    let expired = admit_first_tracked(
        &mut state,
        &first_header(7, 4, Some(8), false),
        b"aaaa",
        start,
    )
    .expect("the first partial is tracked");

    // The same key is reused once the old partial has expired; admission
    // removes the expired assembly first, so this is not a duplicate.
    let later = start + TIMEOUT + Duration::from_secs(1);
    let replacement = admit_first_tracked(
        &mut state,
        &first_header(7, 4, Some(8), false),
        b"bbbb",
        later,
    )
    .expect("an expired key can be reused");
    assert_ne!(
        expired, replacement,
        "the identities must distinguish the two assemblies"
    );
    assert!(state.is_streaming_key(MessageKey(7)));

    let reported = state.purge_expired_detailed_at(later);
    assert_eq!(
        reported.streaming().len(),
        1,
        "only the expired identity is reported"
    );
    assert_eq!(
        reported.streaming().first().copied(),
        Some(expired),
        "the report names the expired assembly, not its replacement"
    );
    assert!(
        !state.discard_streaming_if(expired),
        "a stale notification must not discard the replacement"
    );
    assert!(
        state.is_streaming_key(replacement.key()),
        "the replacement must still be tracked"
    );
}

#[test]
fn admission_expiry_frees_a_concurrent_cap_slot() {
    let cap = NonZeroUsize::new(1).expect("the cap is non-zero");
    let mut state = state_with_limit(1024).with_max_concurrent_assemblies(Some(cap));
    let start = Instant::now();
    admit_first(&mut state, &first_header(1, 0, None, false), b"", start);

    // The only slot is held by an expired partial, so admission must evict it
    // before the cap is consulted.
    let later = start + TIMEOUT + Duration::from_secs(1);
    admit_first(&mut state, &first_header(2, 0, None, false), b"", later);
    assert_eq!(state.streaming_count(), 1, "only the new partial remains");
    assert!(state.is_streaming_key(MessageKey(2)));

    let reported = state.purge_expired_detailed_at(later);
    assert_eq!(
        reported_keys(reported.streaming()),
        [MessageKey(1)],
        "the evicted partial is reported even after its slot was reused"
    );
}
