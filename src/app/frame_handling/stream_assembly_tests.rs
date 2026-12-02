//! Outcomes for streaming continuations that arrive after their deadline.
//!
//! A continuation for an assembly that expired during a read wait is a
//! timeout, not a protocol violation: the frame path must deliver `TimedOut`
//! to the waiting body and must not count the frame as malformed.

use std::{io, num::NonZeroUsize, time::Duration};

use super::{ContinuationFrame, FrameOutcome, accept_streaming_continuation};
use crate::{
    app::frame_handling::DeserFailureTracker,
    message_assembler::{
        ContinuationFrameHeader,
        EnvelopeRouting,
        FirstFrameHeader,
        FirstFrameInput,
        FrameSequence,
        MessageAssemblyState,
        MessageKey,
    },
};

/// A zero timeout expires every partial deterministically.
fn expired_state() -> MessageAssemblyState {
    MessageAssemblyState::new(
        NonZeroUsize::new(1024).expect("non-zero message size"),
        Duration::ZERO,
    )
}

#[test]
fn an_expired_continuation_yields_a_timeout_outcome() {
    let mut state = expired_state();
    let first = FirstFrameInput::new(
        &FirstFrameHeader {
            message_key: MessageKey(1),
            metadata_len: 0,
            body_len: 0,
            total_body_len: Some(1),
            is_last: false,
        },
        EnvelopeRouting::default(),
        Vec::new(),
        b"",
    )
    .expect("the first frame is well formed");
    state
        .accept_streaming_first_frame(first)
        .expect("the first frame is admitted");

    let header = ContinuationFrameHeader {
        message_key: MessageKey(1),
        sequence: Some(FrameSequence(1)),
        body_len: 0,
        is_last: true,
    };
    let frame = ContinuationFrame {
        body: b"",
        header: &header,
    };
    let mut count = 0;
    let mut failures = DeserFailureTracker::new(&mut count, 3);
    let outcome = accept_streaming_continuation(&mut state, &mut failures, None, &frame)
        .expect("recording is not attempted for an expiry");

    match outcome {
        FrameOutcome::StreamFailed { error, .. } => assert_eq!(
            error.kind(),
            io::ErrorKind::TimedOut,
            "an expired continuation must deliver a timeout"
        ),
        _ => panic!("expected a terminal stream failure, got {outcome:?}"),
    }
    assert_eq!(count, 0, "an expiry is not a malformed frame");
}
