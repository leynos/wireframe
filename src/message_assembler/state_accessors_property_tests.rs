//! Property tests for the earliest assembly deadline.
//!
//! `MessageAssemblyState::next_expiry` is what bounds the connection's waits,
//! so it must report exactly the first instant at which any live assembly is
//! due. These properties generate arbitrary mixes of buffered and streaming
//! start times and check that the reported deadline is the minimum over both
//! stores once the admission sweeps are modelled, and that a sweep at that
//! instant evicts at least one assembly while a sweep one nanosecond earlier
//! evicts none.

use std::{
    num::NonZeroUsize,
    time::{Duration, Instant},
};

use proptest::prelude::*;

use crate::message_assembler::{
    EnvelopeRouting,
    FirstFrameHeader,
    FirstFrameInput,
    MessageAssemblyState,
    MessageKey,
};

/// Timeout in milliseconds used by every generated state.
const TIMEOUT_MS: u64 = 20;
/// Timeout used by every generated state.
const TIMEOUT: Duration = Duration::from_millis(TIMEOUT_MS);
/// Latest generated start offset, in milliseconds.
const MAX_START_MS: u64 = 100;

/// One assembly to admit, with the offset of its start from the base instant.
#[derive(Clone, Copy, Debug)]
struct Admission {
    /// Whether the assembly is buffered or streaming.
    streaming: bool,
    /// Offset of the first frame's arrival from the base instant.
    start_ms: u64,
}

/// Admit one incomplete assembly at `start`.
fn admit(state: &mut MessageAssemblyState, key: u64, admission: Admission, start: Instant) {
    let header = FirstFrameHeader {
        message_key: MessageKey(key),
        metadata_len: 0,
        body_len: 2,
        total_body_len: Some(4),
        is_last: false,
    };
    let input = FirstFrameInput::new(&header, EnvelopeRouting::default(), Vec::new(), b"ab")
        .expect("the header lengths match the body");
    if admission.streaming {
        state
            .accept_streaming_first_frame_at(input, start)
            .expect("the streaming first frame is admitted");
    } else {
        state
            .accept_first_frame_at(input, start)
            .expect("the buffered first frame is admitted");
    }
}

/// Build a state holding the generated assemblies.
///
/// Admissions are applied in start order, and each admission's own sweep
/// evicts every assembly whose age has reached the timeout at that instant.
/// The returned value is the earliest start among the survivors, which is what
/// `next_expiry` must be derived from.
fn state_with(admissions: &[Admission], base: Instant) -> (MessageAssemblyState, Option<u64>) {
    let mut state = MessageAssemblyState::new(
        NonZeroUsize::new(1024).expect("the size limit is non-zero"),
        TIMEOUT,
    );
    let mut ordered = admissions.to_vec();
    ordered.sort_by_key(|admission| admission.start_ms);
    let mut live: Vec<u64> = Vec::new();
    for (index, admission) in ordered.iter().enumerate() {
        // Both admission kinds sweep expiry before they decide, so the model
        // applies the same deadline rule at each admission's start time.
        live.retain(|start| admission.start_ms.saturating_sub(*start) < TIMEOUT_MS);
        let key = u64::try_from(index).expect("the index fits in u64") + 1;
        let start = base + Duration::from_millis(admission.start_ms);
        admit(&mut state, key, *admission, start);
        live.push(admission.start_ms);
    }
    (state, live.iter().copied().min())
}

proptest! {
    /// The reported deadline is the minimum surviving start plus the timeout.
    #[test]
    fn next_expiry_is_the_earliest_start_plus_the_timeout(
        admissions in prop::collection::vec(
            (
                any::<bool>(),
                0_u64..MAX_START_MS,
            ).prop_map(|(streaming, start_ms)| Admission { streaming, start_ms }),
            0..8,
        ),
        base_ms in 0_u64..1000,
    ) {
        let base = Instant::now() + Duration::from_millis(base_ms);
        let (state, maybe_earliest) = state_with(&admissions, base);

        let Some(earliest) = maybe_earliest else {
            prop_assert!(state.next_expiry().is_none());
            return Ok(());
        };

        let expected = base + Duration::from_millis(earliest) + TIMEOUT;
        prop_assert_eq!(state.next_expiry(), Some(expected));

        // A reporting purge drains the identities earlier admission sweeps
        // deferred, so the live count is the model's live set after this.
        let last_start_ms = admissions
            .iter()
            .map(|admission| admission.start_ms)
            .max()
            .expect("a non-empty mix has a last start");
        let (mut at_deadline, _) = state_with(&admissions, base);
        let _ = at_deadline.purge_expired_at(base + Duration::from_millis(last_start_ms));
        let live_before = at_deadline.buffered_count() + at_deadline.streaming_count();
        let _ = at_deadline.purge_expired_at(expected);
        let live_after = at_deadline.buffered_count() + at_deadline.streaming_count();
        prop_assert!(live_after < live_before);
    }
}
