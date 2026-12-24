//! Unit tests for routed correlated calls.
//!
//! Each test drives `call_correlated_routed` against a scripted server, so the
//! assertions describe which frame was returned as the reply, which frame was
//! delivered to the sink, and which frame was retained after a sink failure.

use std::num::NonZeroUsize;

use rstest::rstest;
use tokio::sync::mpsc;

use super::{
    streaming_infra::{TestStreamEnvelope, run_scripted_stream},
    unsolicited_support::{
        PUSH_ID,
        REPLY_ID,
        frame,
        ignoring_push_classifier,
        notification_classifier,
        push,
        reply,
        router,
        terminator,
    },
};
use crate::client::{
    ClientError,
    CorrelationClassifier,
    InboundClass,
    InboundClassifier,
    UnsolicitedRouter,
    UnsolicitedSinkError,
};

#[tokio::test]
async fn call_routes_none_and_foreign_pushes_before_the_reply() {
    let frames = vec![push(None, &[1]), push(Some(999), &[2]), reply(1, &[9])];
    run_scripted_stream(frames, |mut client| async move {
        let (mut router, mut sink) = router(8);

        let response = client
            .call_correlated_routed(frame(REPLY_ID, None, &[]), &mut router)
            .await
            .expect("routed call");

        assert_eq!(response.payload, vec![9], "the matching reply is returned");
        assert_eq!(
            sink.try_recv().expect("first push").payload,
            vec![1],
            "the absent-identifier push arrives first"
        );
        assert_eq!(
            sink.try_recv().expect("second push").payload,
            vec![2],
            "the foreign-identifier push arrives second"
        );
        assert!(sink.try_recv().is_err(), "no third frame is routed");
        Ok(())
    })
    .await
    .expect("scripted server joins");
}

/// How a coincident-identifier push frame should be handled.
#[derive(Clone, Copy, Debug)]
enum PushHandling {
    /// Deliver the push to the unsolicited sink.
    Notification,
    /// Consume the push without delivering it.
    Ignore,
}

impl PushHandling {
    fn classifier(self) -> fn(&TestStreamEnvelope, u64) -> InboundClass {
        match self {
            Self::Notification => notification_classifier,
            Self::Ignore => ignoring_push_classifier,
        }
    }

    fn expected_sink_payload(self) -> Option<Vec<u8>> {
        match self {
            Self::Notification => Some(vec![1]),
            Self::Ignore => None,
        }
    }

    fn sink_expectation(self) -> &'static str {
        match self {
            Self::Notification => {
                "a notification with the same numeric identifier must not answer the call"
            }
            Self::Ignore => "ignored frames are consumed without delivery",
        }
    }
}

#[rstest]
#[case::notification(PushHandling::Notification)]
#[case::ignored(PushHandling::Ignore)]
#[tokio::test]
async fn call_applies_the_classifier_to_a_coincident_push(#[case] handling: PushHandling) {
    let frames = vec![frame(PUSH_ID, Some(1), &[1]), reply(1, &[9])];
    run_scripted_stream(frames, |mut client| async move {
        let (mut router, mut sink) =
            UnsolicitedRouter::with_classifier(handling.classifier(), NonZeroUsize::MIN);

        let response = client
            .call_correlated_routed(frame(REPLY_ID, None, &[]), &mut router)
            .await
            .expect("routed call");

        assert_eq!(response.payload, vec![9], "the reply is returned");
        let delivered_payload = sink.try_recv().ok().map(|envelope| envelope.payload);
        assert_eq!(
            delivered_payload,
            handling.expected_sink_payload(),
            "{}",
            handling.sink_expectation()
        );
        Ok(())
    })
    .await
    .expect("scripted server joins");
}

/// Drive a routed call whose only frame cannot answer it, and return the error.
async fn reject_unanswerable_frame(frames: Vec<TestStreamEnvelope>) -> ClientError {
    run_scripted_stream(frames, |mut client| async move {
        // Claim every frame as a reply so the guard, rather than the classifier,
        // decides whether the identifier can answer the call.
        let classifier = |_packet: &TestStreamEnvelope, _expected: u64| InboundClass::Reply;
        let (mut router, _sink) = UnsolicitedRouter::with_classifier(classifier, NonZeroUsize::MIN);

        let error = client
            .call_correlated_routed(frame(REPLY_ID, None, &[]), &mut router)
            .await
            .expect_err("this frame must not be accepted as the reply");
        Ok(error)
    })
    .await
    .expect("scripted server joins")
}

/// Assert the call failed with a correlation mismatch against `expected`.
fn assert_correlation_mismatch(error: ClientError, received: Option<u64>, reason: &str) {
    match error {
        ClientError::CorrelationMismatch {
            expected,
            received: actual,
        } => {
            assert_eq!(expected, Some(1), "the auto-generated request identifier");
            assert_eq!(actual, received, "{reason}");
        }
        other => panic!("expected CorrelationMismatch, got {other:?}"),
    }
}

#[tokio::test]
async fn call_rejects_a_reply_classified_with_a_foreign_identifier() {
    let error = reject_unanswerable_frame(vec![terminator(Some(999))]).await;
    assert_correlation_mismatch(error, Some(999), "the foreign identifier");
}

#[tokio::test]
async fn call_rejects_a_reply_with_no_identifier() {
    let error = reject_unanswerable_frame(vec![frame(REPLY_ID, None, &[10])]).await;
    assert_correlation_mismatch(error, None, "an absent identifier cannot answer the call");
}

#[test]
fn channel_clamps_capacity_to_tokio_limit() {
    let (_, max_receiver) = UnsolicitedRouter::<TestStreamEnvelope>::channel(NonZeroUsize::MAX);
    assert_eq!(
        max_receiver.max_capacity(),
        tokio::sync::Semaphore::MAX_PERMITS,
        "an oversized capacity is clamped rather than panicking"
    );

    let (_, min_receiver) = UnsolicitedRouter::<TestStreamEnvelope>::channel(NonZeroUsize::MIN);
    assert_eq!(
        min_receiver.max_capacity(),
        1,
        "ordinary capacities are preserved"
    );
}

#[tokio::test]
async fn call_reuses_the_router_across_successive_operations() {
    let frames = vec![reply(1, &[9]), reply(2, &[8])];
    run_scripted_stream(frames, |mut client| async move {
        let (mut router, _sink) = router(8);

        let first = client
            .call_correlated_routed(frame(REPLY_ID, None, &[]), &mut router)
            .await
            .expect("first routed call");
        assert_eq!(first.payload, vec![9], "the first reply is returned");

        let second = client
            .call_correlated_routed(frame(REPLY_ID, None, &[]), &mut router)
            .await
            .expect("second routed call");
        assert_eq!(
            second.payload,
            vec![8],
            "the same router serves the next operation"
        );
        Ok(())
    })
    .await
    .expect("scripted server joins");
}

#[tokio::test]
async fn call_overflow_retains_the_rejected_packet_and_recycles() {
    let frames = vec![push(None, &[1]), push(None, &[2]), reply(1, &[9])];
    run_scripted_stream(frames, |mut client| async move {
        let (mut router, mut sink) = router(1);

        let error = client
            .call_correlated_routed(frame(REPLY_ID, None, &[]), &mut router)
            .await
            .expect_err("the second push must overflow a capacity-one sink");

        match error {
            ClientError::UnsolicitedSink(UnsolicitedSinkError::Full) => {}
            other => panic!("expected a full sink, got {other:?}"),
        }
        assert!(
            error.should_recycle_connection(),
            "an overflow loses wire ordering and must recycle the connection"
        );
        assert_eq!(
            sink.try_recv().expect("first push").payload,
            vec![1],
            "the first push was delivered"
        );
        assert!(
            router.has_rejected(),
            "the rejected packet is retained for recovery"
        );
        assert_eq!(
            router.take_rejected().expect("retained push").payload,
            vec![2],
            "the rejected packet can be recovered without loss"
        );
        assert!(!router.has_rejected(), "recovery clears the rejection slot");
        Ok(())
    })
    .await
    .expect("scripted server joins");
}

#[tokio::test]
async fn call_refuses_to_start_with_a_retained_packet() {
    let frames = vec![push(None, &[1]), push(None, &[2]), reply(1, &[9])];
    run_scripted_stream(frames, |mut client| async move {
        let (mut router, _sink) = router(1);

        client
            .call_correlated_routed(frame(REPLY_ID, None, &[]), &mut router)
            .await
            .expect_err("the first call overflows");
        let error = client
            .call_correlated_routed(frame(REPLY_ID, None, &[]), &mut router)
            .await
            .expect_err("a retained packet blocks the next routed call");

        match error {
            ClientError::UnsolicitedSink(UnsolicitedSinkError::RejectedPending) => {}
            other => panic!("expected RejectedPending, got {other:?}"),
        }
        assert!(
            !error.should_recycle_connection(),
            "a retained packet the caller can still recover does not damage the socket"
        );
        Ok(())
    })
    .await
    .expect("scripted server joins");
}

#[tokio::test]
async fn call_reports_a_closed_sink() {
    let frames = vec![push(None, &[1]), reply(1, &[9])];
    run_scripted_stream(frames, |mut client| async move {
        let (sender, receiver) = mpsc::channel(2);
        drop(receiver);
        let mut router = UnsolicitedRouter::new(CorrelationClassifier, sender);

        let error = client
            .call_correlated_routed(frame(REPLY_ID, None, &[]), &mut router)
            .await
            .expect_err("a dropped receiver closes the sink");

        match error {
            ClientError::UnsolicitedSink(UnsolicitedSinkError::Closed) => {}
            other => panic!("expected a closed sink, got {other:?}"),
        }
        assert!(
            error.should_recycle_connection(),
            "a lost unsolicited frame leaves a pooled connection unsafe"
        );
        assert_eq!(
            router.take_rejected().expect("retained push").payload,
            vec![1],
            "a closed sink still retains the rejected packet"
        );
        Ok(())
    })
    .await
    .expect("scripted server joins");
}

#[test]
fn default_classifier_separates_terminators_and_correlated_frames() {
    let mut classifier = CorrelationClassifier;
    let matching = reply(42, &[]);
    let absent = push(None, &[]);
    let terminator_frame = frame(0, None, &[]);

    assert_eq!(
        classifier.classify(&matching, 42),
        InboundClass::Reply,
        "a frame carrying the in-flight identifier is a reply"
    );
    assert_eq!(
        classifier.classify(&absent, 42),
        InboundClass::Unsolicited,
        "an absent identifier is unsolicited"
    );
    assert_eq!(
        classifier.classify(&terminator_frame, 42),
        InboundClass::Reply,
        "a terminator is always a reply candidate"
    );
    let mut closure = |id: &u32, expected: u64| {
        if u64::from(*id) == expected {
            InboundClass::Reply
        } else {
            InboundClass::Unsolicited
        }
    };
    assert_eq!(
        closure.classify(&7, 7),
        InboundClass::Reply,
        "closures implement the classifier trait"
    );
}
