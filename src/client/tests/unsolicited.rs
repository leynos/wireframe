//! Unit tests for routed correlated calls.
//!
//! Each test drives `call_correlated_routed` against a scripted server, so the
//! assertions describe which frame was returned as the reply, which frame was
//! delivered to the sink, and which frame was retained after a sink failure.

use std::num::NonZeroUsize;

use tokio::sync::mpsc;

use super::{
    streaming_infra::{TestStreamEnvelope, setup_streaming_test},
    unsolicited_support::{
        PUSH_ID,
        REPLY_ID,
        frame,
        notification_classifier,
        push,
        reply,
        router,
        terminator,
    },
};
use crate::{
    client::{
        ClientError,
        CorrelationClassifier,
        InboundClass,
        InboundClassifier,
        UnsolicitedRouter,
        UnsolicitedSinkError,
    },
    correlation::CorrelatableFrame,
};

#[tokio::test]
async fn call_routes_none_and_foreign_pushes_before_the_reply() {
    let frames = vec![push(None, &[1]), push(Some(999), &[2]), reply(1, &[9])];
    let (mut client, server) = setup_streaming_test(frames).await.expect("scripted server");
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

    drop(client);
    server.join().await.expect("scripted server joins");
}

#[tokio::test]
async fn call_uses_the_classifier_for_coincident_identifiers() {
    let frames = vec![push(Some(1), &[1]), reply(1, &[9])];
    let (mut client, server) = setup_streaming_test(frames).await.expect("scripted server");
    let (mut router, mut sink) =
        UnsolicitedRouter::with_classifier(notification_classifier, NonZeroUsize::MIN);

    let response = client
        .call_correlated_routed(frame(REPLY_ID, None, &[]), &mut router)
        .await
        .expect("routed call");

    assert_eq!(response.payload, vec![9], "the reply is returned");
    assert_eq!(
        sink.try_recv().expect("notification").payload,
        vec![1],
        "a notification with the same numeric identifier must not answer the call"
    );

    drop(client);
    server.join().await.expect("scripted server joins");
}

#[tokio::test]
async fn call_ignores_frames_the_classifier_discards() {
    let frames = vec![frame(PUSH_ID, Some(1), &[1]), reply(1, &[9])];
    let (mut client, server) = setup_streaming_test(frames).await.expect("scripted server");
    let classifier = |packet: &TestStreamEnvelope, expected: u64| {
        if packet.id == PUSH_ID {
            InboundClass::Ignore
        } else if packet.correlation_id() == Some(expected) {
            InboundClass::Reply
        } else {
            InboundClass::Unsolicited
        }
    };
    let (mut router, mut sink) = UnsolicitedRouter::with_classifier(classifier, NonZeroUsize::MIN);

    let response = client
        .call_correlated_routed(frame(REPLY_ID, None, &[]), &mut router)
        .await
        .expect("routed call");

    assert_eq!(response.payload, vec![9], "the reply is still returned");
    assert!(
        sink.try_recv().is_err(),
        "ignored frames are consumed without delivery"
    );

    drop(client);
    server.join().await.expect("scripted server joins");
}

#[tokio::test]
async fn call_rejects_a_reply_classified_with_a_foreign_identifier() {
    let frames = vec![terminator(Some(999))];
    let (mut client, server) = setup_streaming_test(frames).await.expect("scripted server");
    // Claim every frame as a reply so the guard, rather than the classifier,
    // decides that a foreign identifier cannot answer the call.
    let classifier = |_packet: &TestStreamEnvelope, _expected: u64| InboundClass::Reply;
    let (mut router, _sink) = UnsolicitedRouter::with_classifier(classifier, NonZeroUsize::MIN);

    let error = client
        .call_correlated_routed(frame(REPLY_ID, None, &[]), &mut router)
        .await
        .expect_err("a foreign identifier must not be accepted as the reply");

    match error {
        ClientError::CorrelationMismatch { expected, received } => {
            assert_eq!(expected, Some(1), "the auto-generated request identifier");
            assert_eq!(received, Some(999), "the foreign identifier");
        }
        other => panic!("expected CorrelationMismatch, got {other:?}"),
    }

    drop(client);
    server.join().await.expect("scripted server joins");
}

#[tokio::test]
async fn call_rejects_a_reply_with_no_identifier() {
    let frames = vec![frame(REPLY_ID, None, &[10])];
    let (mut client, server) = setup_streaming_test(frames).await.expect("scripted server");
    let classifier = |_packet: &TestStreamEnvelope, _expected: u64| InboundClass::Reply;
    let (mut router, _sink) = UnsolicitedRouter::with_classifier(classifier, NonZeroUsize::MIN);

    let error = client
        .call_correlated_routed(frame(REPLY_ID, None, &[]), &mut router)
        .await
        .expect_err("an absent identifier must not be accepted as the reply");

    match error {
        ClientError::CorrelationMismatch { expected, received } => {
            assert_eq!(expected, Some(1), "the auto-generated request identifier");
            assert_eq!(
                received, None,
                "an absent identifier cannot answer the call"
            );
        }
        other => panic!("expected CorrelationMismatch, got {other:?}"),
    }

    drop(client);
    server.join().await.expect("scripted server joins");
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
    let (mut client, server) = setup_streaming_test(frames).await.expect("scripted server");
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

    drop(client);
    server.join().await.expect("scripted server joins");
}

#[tokio::test]
async fn call_overflow_retains_the_rejected_packet_and_recycles() {
    let frames = vec![push(None, &[1]), push(None, &[2]), reply(1, &[9])];
    let (mut client, server) = setup_streaming_test(frames).await.expect("scripted server");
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

    drop(client);
    server.join().await.expect("scripted server joins");
}

#[tokio::test]
async fn call_refuses_to_start_with_a_retained_packet() {
    let frames = vec![push(None, &[1]), push(None, &[2]), reply(1, &[9])];
    let (mut client, server) = setup_streaming_test(frames).await.expect("scripted server");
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

    drop(client);
    server.join().await.expect("scripted server joins");
}

#[tokio::test]
async fn call_reports_a_closed_sink() {
    let frames = vec![push(None, &[1]), reply(1, &[9])];
    let (mut client, server) = setup_streaming_test(frames).await.expect("scripted server");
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

    drop(client);
    server.join().await.expect("scripted server joins");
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
