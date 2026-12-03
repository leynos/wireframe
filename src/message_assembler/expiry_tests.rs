//! Tests for deadline-indexed assembly expiry (issue #830).
//!
//! These cover staggered deadlines, insertion order, the zero-timeout edge,
//! automatic purging on the continuation path, and safe same-key reuse.

use std::{
    collections::BTreeSet,
    num::NonZeroUsize,
    time::{Duration, Instant},
};

use crate::message_assembler::{
    EnvelopeRouting,
    FirstFrameInput,
    MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES,
    MessageAssemblyState,
    MessageKey,
    test_helpers::{continuation_header, first_header},
};

/// Build a non-zero message-size or budget limit from a test value.
fn size(value: usize) -> NonZeroUsize {
    NonZeroUsize::new(value).expect("test limit must be non-zero")
}

/// Start a multi-frame assembly for `key` at `now`.
fn start_at(state: &mut MessageAssemblyState, key: u64, body: &[u8], now: Instant) {
    let header = first_header(key, body.len(), false);
    let input = FirstFrameInput::new(&header, EnvelopeRouting::default(), vec![], body)
        .expect("valid first-frame input");
    state
        .accept_first_frame_at(input, now)
        .expect("first frame accepted");
}

/// Collect evicted keys so assertions ignore the index's internal order.
fn evicted_set(state: &mut MessageAssemblyState, now: Instant) -> BTreeSet<MessageKey> {
    state
        .purge_expired_at(now)
        .buffered()
        .iter()
        .copied()
        .collect()
}

#[test]
fn purge_evicts_staggered_deadlines_before_at_and_after_timeout() {
    let timeout = Duration::from_secs(30);
    let mut state = MessageAssemblyState::new(size(1024), timeout);
    let base = Instant::now();
    start_at(&mut state, 1, b"", base);
    start_at(&mut state, 2, b"", base + Duration::from_secs(10));
    start_at(&mut state, 3, b"", base + Duration::from_secs(20));

    assert!(
        evicted_set(&mut state, base + Duration::from_secs(29)).is_empty(),
        "nothing expires before the first deadline"
    );
    assert_eq!(
        evicted_set(&mut state, base + Duration::from_secs(30)),
        BTreeSet::from([MessageKey(1)]),
        "the deadline itself is expired"
    );
    assert_eq!(
        evicted_set(&mut state, base + Duration::from_secs(40)),
        BTreeSet::from([MessageKey(2)]),
        "only the second deadline has passed"
    );
    assert_eq!(
        evicted_set(&mut state, base + Duration::from_secs(50)),
        BTreeSet::from([MessageKey(3)]),
        "the last deadline has passed"
    );
    assert_eq!(state.buffered_count(), 0, "every assembly was evicted");
}

#[test]
fn purge_follows_start_times_not_insertion_order() {
    let mut state = MessageAssemblyState::new(size(1024), Duration::from_secs(30));
    let base = Instant::now();
    start_at(&mut state, 1, b"", base + Duration::from_secs(20));
    start_at(&mut state, 2, b"", base);
    start_at(&mut state, 3, b"", base + Duration::from_secs(10));

    assert_eq!(
        evicted_set(&mut state, base + Duration::from_secs(35)),
        BTreeSet::from([MessageKey(2)]),
        "only the earliest start time is expired"
    );
    assert_eq!(state.buffered_count(), 2, "the younger assemblies survive");
}

/// A zero timeout is deliberately pinned: it is not a "disabled" sentinel.
///
/// The expiry predicate is the saturated age
/// `now.saturating_duration_since(start) >= timeout`, unchanged from before
/// the index. A zero timeout therefore expires every assembly, including one
/// whose start lies after the sweep, because a negative age saturates to zero.
/// Pinning that here keeps the shared predicate honest instead of adding a
/// special case for future start times.
#[test]
fn zero_timeout_expires_assemblies_started_after_the_sweep() {
    let mut state = MessageAssemblyState::new(size(1024), Duration::ZERO);
    let base = Instant::now();
    start_at(&mut state, 1, b"", base + Duration::from_secs(10));

    let evicted = state.purge_expired_at(base);
    assert_eq!(
        evicted.buffered(),
        &[MessageKey(1)][..],
        "a zero timeout expires every assembly, including a future start"
    );
}

#[test]
fn a_sweep_before_a_non_zero_deadline_retains_the_assembly() {
    let mut state = MessageAssemblyState::new(size(1024), Duration::from_secs(30));
    let base = Instant::now();
    start_at(&mut state, 1, b"", base + Duration::from_secs(10));

    assert!(
        state.purge_expired_at(base).is_empty(),
        "a future start cannot have expired under a non-zero timeout"
    );
    assert_eq!(state.buffered_count(), 1, "the assembly is retained");
}

#[test]
fn a_same_instant_deadline_tie_evicts_every_tied_key() {
    let mut state = MessageAssemblyState::new(size(1024), Duration::from_secs(30));
    let base = Instant::now();
    start_at(&mut state, 1, b"", base);
    start_at(&mut state, 2, b"", base);

    assert_eq!(
        evicted_set(&mut state, base + Duration::from_secs(30)),
        BTreeSet::from([MessageKey(1), MessageKey(2)]),
        "one sweep removes every key sharing a deadline"
    );
    assert_eq!(state.buffered_count(), 0, "no tied entry survives");
}

#[test]
fn continuation_acceptance_purges_expired_entries_and_reuses_headroom() {
    let timeout = Duration::from_secs(30);
    let budget = 2 * MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES + 20;
    let mut state =
        MessageAssemblyState::with_budgets(size(1024), timeout, Some(size(budget)), None);
    let base = Instant::now();

    // Key 2 starts first and is expired by the continuation sweep; key 1
    // starts later and survives with only 11 seconds of age.
    start_at(&mut state, 2, b"0123456789", base);
    start_at(&mut state, 1, b"0123456789", base + Duration::from_secs(20));
    assert_eq!(
        state.total_charged_bytes(),
        2 * MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES + 20,
        "both entries fill the budget exactly"
    );

    let cont = continuation_header(1, 1, 10, true);
    let message = state
        .accept_continuation_frame_at(&cont, b"abcdefghij", base + Duration::from_secs(31))
        .expect("purging key 2 frees enough headroom")
        .expect("key 1 completes");
    assert_eq!(message.body(), b"0123456789abcdefghij", "body is assembled");
    assert_eq!(state.buffered_count(), 0, "no assembly remains");
    assert_eq!(state.total_buffered_bytes(), 0, "all payload is released");
}

/// Start a streaming first frame for `key` at `now`.
fn start_streaming_at(state: &mut MessageAssemblyState, key: u64, now: Instant) {
    let header = first_header(key, 0, false);
    let input = FirstFrameInput::new(&header, EnvelopeRouting::default(), vec![], b"")
        .expect("valid streaming first-frame input");
    state
        .accept_streaming_first_frame_at(input, now)
        .expect("streaming first frame admitted");
}

#[test]
fn streaming_deadline_index_tracks_insert_remove_and_purge() {
    let mut state = MessageAssemblyState::new(size(1024), Duration::from_secs(30));
    let base = Instant::now();
    start_streaming_at(&mut state, 1, base);
    start_streaming_at(&mut state, 2, base);
    assert_eq!(
        state.streaming_count(),
        2,
        "two streaming partials are tracked"
    );
    assert_eq!(
        state.indexed_streaming_deadlines(),
        2,
        "each streaming partial has one deadline record"
    );

    let final_chunk = continuation_header(1, 1, 0, true);
    state
        .accept_streaming_continuation_at(&final_chunk, b"", base + Duration::from_secs(1))
        .expect("the final chunk completes key 1");
    assert_eq!(state.streaming_count(), 1, "completion removes key 1");
    assert_eq!(
        state.indexed_streaming_deadlines(),
        1,
        "completion removes its deadline record"
    );

    let purged = state.purge_expired_detailed_at(base + Duration::from_secs(31));
    assert_eq!(
        purged.streaming().len(),
        1,
        "the expired partial is reported"
    );
    assert_eq!(state.streaming_count(), 0, "the expired partial is removed");
    assert_eq!(
        state.indexed_streaming_deadlines(),
        0,
        "the expired deadline record is removed"
    );
}

/// Streaming partials add no charge, even beside a buffered partial.
///
/// The charged total covers buffered payload plus one fixed charge per
/// buffered entry. A streaming partial retains no payload and carries no entry
/// charge, though it still occupies a cap slot; its chunks are metered through
/// the connection queue when they are admitted.
#[test]
fn streaming_partials_are_excluded_from_the_charged_totals() {
    let mut state = MessageAssemblyState::with_budgets(
        size(1024),
        Duration::from_secs(30),
        Some(size(4096)),
        None,
    );
    let base = Instant::now();
    start_at(&mut state, 1, b"body", base);
    start_streaming_at(&mut state, 2, base);

    // A delivered chunk changes neither total: the streaming partial records
    // ordering and byte counts, not payload.
    let chunk = continuation_header(2, 1, 4, false);
    state
        .accept_streaming_continuation_at(&chunk, b"data", base + Duration::from_secs(1))
        .expect("the streaming chunk is admitted");

    assert_eq!(
        state.total_buffered_bytes(),
        b"body".len(),
        "only the buffered partial's payload is counted"
    );
    assert_eq!(
        state.total_charged_bytes(),
        MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES + b"body".len(),
        "the streaming partial adds no entry charge"
    );
}

#[test]
fn first_frame_admission_purges_expired_entries_and_reuses_headroom() {
    let timeout = Duration::from_secs(30);
    let budget = 2 * MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES + 20;
    let mut state =
        MessageAssemblyState::with_budgets(size(1024), timeout, Some(size(budget)), None);
    let base = Instant::now();

    // Two ten-byte entries fill the budget exactly. Key 2 starts at the base
    // time, so it is expired by the next admission 31 seconds later.
    start_at(&mut state, 2, b"0123456789", base);
    start_at(&mut state, 1, b"0123456789", base + Duration::from_secs(20));
    assert_eq!(
        state.total_charged_bytes(),
        2 * MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES + 20,
        "both entries fill the budget exactly"
    );

    // Without the automatic purge this third entry would be refused: its 74
    // charged bytes cannot fit alongside two full entries.
    start_at(&mut state, 3, b"0123456789", base + Duration::from_secs(31));
    assert_eq!(
        state.buffered_count(),
        2,
        "the expired entry is purged and the new one admitted"
    );
    assert_eq!(
        state.total_charged_bytes(),
        2 * MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES + 20,
        "the new entry takes exactly the purged entry's headroom"
    );
}

#[test]
fn same_key_is_reusable_after_expiry() {
    let mut state = MessageAssemblyState::new(size(1024), Duration::from_secs(30));
    let base = Instant::now();
    start_at(&mut state, 7, b"old", base);
    assert_eq!(state.total_buffered_bytes(), 3, "old assembly is buffered");

    let evicted = state.purge_expired_at(base + Duration::from_secs(31));
    assert_eq!(
        evicted.buffered(),
        &[MessageKey(7)][..],
        "the old assembly expires"
    );
    assert_eq!(state.total_buffered_bytes(), 0, "its payload is released");

    start_at(&mut state, 7, b"new", base + Duration::from_secs(31));
    assert_eq!(
        state.total_buffered_bytes(),
        3,
        "the same key starts a fresh assembly"
    );
    assert_eq!(state.buffered_count(), 1, "only the fresh assembly exists");

    // The replacement carries its own deadline: a sweep before it expires
    // leaves the new assembly alone, so the index did not retain the old
    // deadline for the reused key.
    let early = state.purge_expired_at(base + Duration::from_secs(60));
    assert!(early.is_empty(), "the replacement has not expired yet");
    assert_eq!(state.buffered_count(), 1, "the replacement survives");
    assert_eq!(
        state.total_buffered_bytes(),
        3,
        "the replacement still holds its payload"
    );

    let late = state.purge_expired_at(base + Duration::from_secs(61));
    assert_eq!(
        late.buffered(),
        &[MessageKey(7)][..],
        "the replacement expires on its own deadline"
    );
}
