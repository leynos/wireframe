//! Expiry reporting for streaming assemblies.
//!
//! A streaming eviction is not just bookkeeping: a handler is waiting on a body
//! that will never complete, and only the connection loop can fail it. These
//! tests pin that the purge call which evicts a streaming assembly returns its
//! identity in that same call, and that admission never evicts one silently.

use super::*;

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

    let late = state.purge_expired_detailed_at(start + Duration::from_secs(61));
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
fn the_evicting_purge_returns_the_streaming_identity() {
    let mut state = state_with_limit(1024);
    let key = MessageKey(9);
    let start = Instant::now();
    admit_first(&mut state, &first_header(9, 4, None, false), b"aaaa", start);

    let now = start + TIMEOUT + Duration::from_secs(1);
    let evicted = state.purge_expired_at(now);
    assert_eq!(
        reported_keys(evicted.streaming()),
        [key],
        "the call that evicts the partial must return its identity"
    );
    assert!(
        evicted.buffered().is_empty(),
        "no buffered assembly had expired"
    );
    assert_eq!(state.streaming_count(), 0, "the expired partial is gone");
    assert!(
        state.purge_expired_detailed_at(now).is_empty(),
        "a reported eviction is not reported twice"
    );
}

#[test]
fn one_sweep_reports_buffered_and_streaming_evictions_together() {
    let mut state = state_with_limit(1024);
    let start = Instant::now();
    admit_first(&mut state, &first_header(1, 0, None, false), b"", start);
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
}

#[test]
fn admission_leaves_streaming_expiry_to_the_reporting_purge() {
    let mut state = state_with_limit(1024);
    let start = Instant::now();
    let expired = first_header(1, 4, Some(8), false);
    admit_first(&mut state, &expired, b"abcd", start);

    // Admitting an unrelated buffered message after the timeout sweeps only
    // buffered entries, so the streaming partial outlives the admission even
    // though it has expired.
    let later = start + TIMEOUT + Duration::from_secs(1);
    let unrelated = first_header(3, 2, Some(4), false);
    let input = FirstFrameInput::new(&unrelated, EnvelopeRouting::default(), Vec::new(), b"xy")
        .expect("valid buffered first frame");
    state
        .accept_first_frame_at(input, later)
        .expect("buffered admission succeeds");
    assert!(
        state.is_streaming_key(MessageKey(1)),
        "admission must not evict a streaming partial it cannot report"
    );

    let reported = state.purge_expired_detailed_at(later);
    assert_eq!(
        reported_keys(reported.streaming()),
        [MessageKey(1)],
        "the reporting purge returns the identity it evicted"
    );

    let repeated = state.purge_expired_detailed_at(later);
    assert!(
        repeated.streaming().is_empty(),
        "an eviction is reported once"
    );
}
