//! Routed-stream tests driven by a protocol classifier.
//!
//! The default `CorrelationClassifier` sends every frame without the in-flight
//! identifier to the sink, so the reply guard and the `Ignore` path are only
//! reachable through a custom classifier. These tests supply one and assert
//! that a misclassified reply is rejected and an ignored frame is consumed
//! without being yielded or routed.

use std::num::NonZeroUsize;

use futures::StreamExt;

use super::{
    streaming_infra::{TestStreamEnvelope, setup_streaming_test},
    unsolicited_support::{PUSH_ID, REPLY_ID, TEST_CID, frame, reply, request, terminator},
};
use crate::{
    client::{ClientError, InboundClass, UnsolicitedRouter},
    correlation::CorrelatableFrame,
};

#[tokio::test]
async fn stream_rejects_a_foreign_data_frame_classified_as_a_reply() {
    let frames = vec![reply(999, &[10])];
    let (mut client, _server) = setup_streaming_test(frames).await.expect("scripted server");
    // Claim every frame as a reply so the stream's identifier guard, not the
    // classifier, rejects the foreign data frame.
    let classifier = |_packet: &TestStreamEnvelope, _expected: u64| InboundClass::Reply;
    let (mut router, _sink) = UnsolicitedRouter::with_classifier(classifier, NonZeroUsize::MIN);

    let mut stream = client
        .call_streaming_routed::<TestStreamEnvelope, _>(request(TEST_CID), &mut router)
        .await
        .expect("routed stream");

    match stream.next().await.expect("first frame") {
        Err(ClientError::StreamCorrelationMismatch { expected, received }) => {
            assert_eq!(expected, Some(TEST_CID), "the in-flight identifier");
            assert_eq!(received, Some(999), "the foreign identifier");
        }
        other => panic!("expected StreamCorrelationMismatch, got {other:?}"),
    }
    assert!(stream.is_terminated(), "a mismatch terminates the stream");
    assert!(
        stream.next().await.is_none(),
        "the stream is fused after the mismatch"
    );
}

#[tokio::test]
async fn stream_rejects_a_reply_with_no_identifier() {
    let frames = vec![frame(REPLY_ID, None, &[10])];
    let (mut client, _server) = setup_streaming_test(frames).await.expect("scripted server");
    let classifier = |_packet: &TestStreamEnvelope, _expected: u64| InboundClass::Reply;
    let (mut router, _sink) = UnsolicitedRouter::with_classifier(classifier, NonZeroUsize::MIN);

    let mut stream = client
        .call_streaming_routed::<TestStreamEnvelope, _>(request(TEST_CID), &mut router)
        .await
        .expect("routed stream");

    match stream.next().await.expect("first frame") {
        Err(ClientError::StreamCorrelationMismatch { expected, received }) => {
            assert_eq!(expected, Some(TEST_CID), "the in-flight identifier");
            assert_eq!(
                received, None,
                "an absent identifier cannot answer the stream"
            );
        }
        other => panic!("expected StreamCorrelationMismatch, got {other:?}"),
    }
    assert!(stream.is_terminated(), "a mismatch terminates the stream");
    assert!(stream.next().await.is_none(), "the stream is fused");
}

#[tokio::test]
async fn stream_consumes_ignored_frames_without_yielding_or_routing_them() {
    let frames = vec![
        frame(PUSH_ID, Some(1), &[1]),
        reply(TEST_CID, &[20]),
        terminator(Some(TEST_CID)),
    ];
    let (mut client, _server) = setup_streaming_test(frames).await.expect("scripted server");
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

    let mut stream = client
        .call_streaming_routed::<TestStreamEnvelope, _>(request(TEST_CID), &mut router)
        .await
        .expect("routed stream");

    let reply_frame = stream
        .next()
        .await
        .expect("the reply after the ignored frame")
        .expect("reply");
    assert_eq!(reply_frame.payload, vec![20], "the reply is yielded");
    assert!(
        sink.try_recv().is_err(),
        "ignored frames are consumed without delivery"
    );
    assert!(
        stream.next().await.is_none(),
        "the terminator ends the stream"
    );
    assert_eq!(stream.frame_count(), 1, "only the reply frame is counted");
}
