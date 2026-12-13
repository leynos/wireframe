//! Property tests for the routed client's classification and overflow rules.
//!
//! The unit tests pin named examples. These properties cover arbitrary frame
//! sequences: the default classifier must return exactly the reply-classified
//! frames in order, deliver every other frame to the sink in order, and stop at
//! the first frame a bounded sink refuses without losing it.

use std::num::NonZeroUsize;

use proptest::prelude::*;

use super::streaming_infra::TestStreamEnvelope;
use crate::client::{ClientError, UnsolicitedRouter, UnsolicitedSinkError};

/// Message identifier the test protocol treats as a stream terminator.
const TERMINATOR_ID: u32 = 0;

/// Correlation identifier used by the overflow property.
const EXPECTED_CORRELATION: u64 = 7;

/// Generate an arbitrary test frame.
fn frame_strategy() -> impl Strategy<Value = TestStreamEnvelope> {
    (
        0u32..4u32,
        prop::option::of(0u64..4u64),
        prop::collection::vec(any::<u8>(), 0..4),
    )
        .prop_map(|(id, correlation_id, payload)| TestStreamEnvelope {
            id,
            correlation_id,
            payload,
        })
}

/// Report whether the default classifier calls `frame` a reply.
fn is_reply(frame: &TestStreamEnvelope, expected: u64) -> bool {
    frame.id == TERMINATOR_ID || frame.correlation_id == Some(expected)
}

/// Collect every frame currently queued on `sink`.
fn drain(sink: &mut tokio::sync::mpsc::Receiver<TestStreamEnvelope>) -> Vec<TestStreamEnvelope> {
    std::iter::from_fn(|| sink.try_recv().ok()).collect()
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 128, ..ProptestConfig::default() })]

    /// Every frame is either returned as a reply or delivered unsolicited, in
    /// input order, with no frame in both groups.
    #[test]
    fn default_classifier_routes_each_frame_in_order(
        frames in prop::collection::vec(frame_strategy(), 0..40),
        expected in any::<u64>(),
    ) {
        let capacity = NonZeroUsize::new(frames.len().saturating_add(1))
            .expect("a frame collection leaves room for its pushes");
        let (mut router, mut sink) = UnsolicitedRouter::channel(capacity);
        let mut replies = Vec::new();
        let mut routed = Vec::new();

        for frame in frames.iter().cloned() {
            let reply_expected = is_reply(&frame, expected);
            let outcome = router
                .route(frame.clone(), expected, frame.payload.len())
                .expect("the sink has capacity");
            if let Some(reply) = outcome {
                prop_assert!(reply_expected, "only a reply-classified frame may be returned");
                replies.push(reply);
            } else {
                prop_assert!(!reply_expected, "a reply-classified frame must not be routed");
                routed.push(frame);
            }
        }

        let expected_replies: Vec<_> = frames
            .iter()
            .filter(|frame| is_reply(frame, expected))
            .cloned()
            .collect();
        let expected_routed: Vec<_> = frames
            .iter()
            .filter(|frame| !is_reply(frame, expected))
            .cloned()
            .collect();

        prop_assert_eq!(replies, expected_replies);
        prop_assert_eq!(drain(&mut sink), expected_routed);
        prop_assert!(!router.has_rejected());
    }

    /// A bounded sink delivers exactly `capacity` frames, refuses the next one,
    /// and retains that refused frame for the caller to recover.
    #[test]
    fn overflow_retains_the_first_refused_frame(
        frames in prop::collection::vec(frame_strategy(), 1..30),
        capacity in 1usize..6,
    ) {
        let unsolicited = frames
            .iter()
            .filter(|frame| !is_reply(frame, EXPECTED_CORRELATION))
            .count();
        prop_assume!(unsolicited > capacity);

        let non_zero = NonZeroUsize::new(capacity).expect("the strategy is non-zero");
        let (mut router, mut sink) = UnsolicitedRouter::channel(non_zero);
        let mut refused = None;

        for frame in frames {
            match router.route(frame.clone(), EXPECTED_CORRELATION, frame.payload.len()) {
                Ok(_) => {}
                Err(ClientError::UnsolicitedSink(UnsolicitedSinkError::Full)) => {
                    refused = Some(frame);
                    break;
                }
                Err(other) => prop_assert!(false, "unexpected sink failure: {other:?}"),
            }
        }

        let refused_frame = refused.expect("unsolicited frames exceed the sink capacity");
        prop_assert_eq!(drain(&mut sink).len(), non_zero.get());
        prop_assert_eq!(router.take_rejected(), Some(refused_frame));
        prop_assert!(!router.has_rejected());
    }
}
