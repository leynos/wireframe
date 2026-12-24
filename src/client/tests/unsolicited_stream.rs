//! Unit tests for routed streaming responses.
//!
//! The scripted frames make the stream order explicit: pushes are observed in
//! arrival order, reply frames keep their position, and the #833 terminator
//! rules are exercised one identifier class at a time.

use std::{
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    task::{Context, Poll},
};

use bytes::Bytes;
use futures::{SinkExt, Stream, StreamExt, TryStreamExt};
use rstest::rstest;
use tokio::{
    io::{DuplexStream, duplex},
    sync::{Notify, mpsc},
    time::timeout,
};
use tokio_util::codec::{Framed, LengthDelimitedCodec};

use super::{
    streaming_infra::{TestStreamEnvelope, run_scripted_stream},
    unsolicited_support::{TEST_CID, push, reply, request, router, terminator},
};
use crate::{
    client::{
        ClientCodecConfig,
        ClientError,
        CorrelationClassifier,
        StreamingResponseExt,
        TracingConfig,
        UnsolicitedRouter,
        UnsolicitedSinkError,
        WireframeClient,
        assembly::ClientAssembly,
        hooks::RequestHooks,
        routed_response_stream::MAX_ROUTED_FRAMES_PER_POLL,
    },
    serializer::{BincodeSerializer, Serializer},
};

#[tokio::test]
async fn stream_routes_a_push_between_two_reply_frames() {
    let frames = vec![
        reply(TEST_CID, &[10]),
        push(None, &[1]),
        reply(TEST_CID, &[20]),
        terminator(Some(TEST_CID)),
    ];
    run_scripted_stream(frames, |mut client| async move {
        let (mut router, mut sink) = router(8);

        let mut stream = client
            .call_streaming_routed::<TestStreamEnvelope, _>(request(TEST_CID), &mut router)
            .await
            .expect("routed stream");

        assert_eq!(
            stream
                .next()
                .await
                .expect("first reply")
                .expect("reply")
                .payload,
            vec![10],
            "the first reply frame is yielded"
        );
        assert!(
            sink.try_recv().is_err(),
            "the push has not been read when the first reply returns"
        );

        assert_eq!(
            stream
                .next()
                .await
                .expect("second reply")
                .expect("reply")
                .payload,
            vec![20],
            "the push does not end the stream"
        );
        assert_eq!(
            sink.try_recv().expect("push").payload,
            vec![1],
            "the push is delivered in arrival order"
        );

        assert!(
            stream.next().await.is_none(),
            "the terminator ends the stream"
        );
        assert_eq!(stream.frame_count(), 2, "only reply frames are counted");
        drop(stream);
        Ok(())
    })
    .await
    .expect("scripted server joins");
}

/// How the terminator frame in a #833 case identifies itself.
#[derive(Clone, Copy, Debug)]
enum TerminatorKind {
    /// The terminator carries the in-flight identifier.
    Matching,
    /// The terminator carries no identifier.
    Absent,
    /// The terminator carries another identifier.
    Foreign,
}

#[rstest]
#[case::matching_after_data(TerminatorKind::Matching, true, false)]
#[case::absent_after_data(TerminatorKind::Absent, true, false)]
#[case::foreign_after_data(TerminatorKind::Foreign, true, true)]
#[case::foreign_on_empty_stream(TerminatorKind::Foreign, false, true)]
#[tokio::test]
async fn routed_terminator_rules(
    #[case] kind: TerminatorKind,
    #[case] with_data: bool,
    #[case] expects_mismatch: bool,
) {
    let terminator_id = match kind {
        TerminatorKind::Matching => Some(TEST_CID),
        TerminatorKind::Absent => None,
        TerminatorKind::Foreign => Some(999),
    };
    let mut frames = Vec::new();
    if with_data {
        frames.push(reply(TEST_CID, &[10]));
    }
    frames.push(terminator(terminator_id));

    run_scripted_stream(frames, |mut client| async move {
        let (mut router, _sink) = router(8);
        let mut stream = client
            .call_streaming_routed::<TestStreamEnvelope, _>(request(TEST_CID), &mut router)
            .await
            .expect("routed stream");

        if with_data {
            assert!(
                stream.next().await.expect("reply frame").is_ok(),
                "the data frame precedes the terminator"
            );
        }
        if expects_mismatch {
            match stream.next().await.expect("terminator result") {
                Err(ClientError::StreamCorrelationMismatch { expected, received }) => {
                    assert_eq!(expected, Some(TEST_CID), "expected identifier");
                    assert_eq!(received, Some(999), "foreign identifier");
                }
                other => panic!("expected StreamCorrelationMismatch, got {other:?}"),
            }
            assert!(stream.is_terminated(), "a mismatch terminates the stream");
        } else {
            assert!(
                stream.next().await.is_none(),
                "the terminator ends the stream cleanly"
            );
        }
        assert!(
            stream.next().await.is_none(),
            "the routed stream is fused after termination"
        );
        drop(stream);
        Ok(())
    })
    .await
    .expect("scripted server joins");
}

#[tokio::test]
async fn stream_overflow_yields_one_error_then_fuses() {
    let frames = vec![
        push(None, &[1]),
        push(None, &[2]),
        reply(TEST_CID, &[10]),
        terminator(Some(TEST_CID)),
    ];
    run_scripted_stream(frames, |mut client| async move {
        let (mut router, mut sink) = router(1);
        let mut stream = client
            .call_streaming_routed::<TestStreamEnvelope, _>(request(TEST_CID), &mut router)
            .await
            .expect("routed stream");

        match stream.next().await.expect("first result") {
            Err(ClientError::UnsolicitedSink(UnsolicitedSinkError::Full)) => {}
            other => panic!("expected a full sink, got {other:?}"),
        }
        assert!(
            sink.try_recv().is_ok(),
            "the first push filled the capacity-one sink"
        );
        assert!(
            stream.next().await.is_none(),
            "the sink error terminates and fuses the stream"
        );
        // Release the stream's borrow of the router before mutating the router.
        drop(stream);
        assert_eq!(
            router.take_rejected().expect("retained push").payload,
            vec![2],
            "the rejected push is retained"
        );
        Ok(())
    })
    .await
    .expect("scripted server joins");
}

#[tokio::test]
async fn stream_reports_a_closed_sink() {
    let frames = vec![push(None, &[1])];
    run_scripted_stream(frames, |mut client| async move {
        let (sender, receiver) = mpsc::channel(1);
        drop(receiver);
        let mut router = UnsolicitedRouter::new(CorrelationClassifier, sender);

        let mut stream = client
            .call_streaming_routed::<TestStreamEnvelope, _>(request(TEST_CID), &mut router)
            .await
            .expect("routed stream");
        match stream.next().await.expect("first result") {
            Err(ClientError::UnsolicitedSink(UnsolicitedSinkError::Closed)) => {}
            other => panic!("expected a closed sink, got {other:?}"),
        }
        // Release the stream's borrow of the router before mutating the router.
        drop(stream);
        assert_eq!(
            router.take_rejected().expect("retained push").payload,
            vec![1],
            "the closed sink retains the push"
        );
        Ok(())
    })
    .await
    .expect("scripted server joins");
}

#[tokio::test]
async fn stream_refuses_to_start_with_a_retained_packet() {
    let frames = vec![push(None, &[1])];
    run_scripted_stream(frames, |mut client| async move {
        let (sender, receiver) = mpsc::channel(1);
        drop(receiver);
        let mut router = UnsolicitedRouter::new(CorrelationClassifier, sender);

        let mut stream = client
            .call_streaming_routed::<TestStreamEnvelope, _>(request(TEST_CID), &mut router)
            .await
            .expect("routed stream");
        stream
            .next()
            .await
            .expect("the push is read")
            .expect_err("the closed sink rejects the push");
        // Release the first stream's borrow before opening the next one.
        drop(stream);

        let Err(error) = client
            .call_streaming_routed::<TestStreamEnvelope, _>(request(TEST_CID), &mut router)
            .await
        else {
            panic!("a retained packet must block the next routed stream");
        };
        match error {
            ClientError::UnsolicitedSink(UnsolicitedSinkError::RejectedPending) => {}
            other => panic!("expected RejectedPending, got {other:?}"),
        }
        Ok(())
    })
    .await
    .expect("scripted server joins");
}

#[tokio::test]
async fn routed_stream_supports_typed_with() {
    let frames = vec![reply(TEST_CID, &[10]), terminator(None)];
    run_scripted_stream(frames, |mut client| async move {
        let (mut router, _sink) = router(8);
        let stream = client
            .call_streaming_routed::<TestStreamEnvelope, _>(request(TEST_CID), &mut router)
            .await
            .expect("routed stream");

        let payloads: Vec<Vec<u8>> = stream
            .typed_with(|frame| Ok(Some(frame.payload)))
            .try_collect()
            .await
            .expect("typed stream");

        assert_eq!(
            payloads,
            vec![vec![10]],
            "typed_with accepts the routed stream"
        );
        Ok(())
    })
    .await
    .expect("scripted server joins");
}

#[path = "unsolicited_stream_burst.rs"]
mod burst;
