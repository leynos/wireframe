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
    streaming_infra::{TestStreamEnvelope, setup_streaming_test},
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
    let (mut client, server) = setup_streaming_test(frames).await.expect("scripted server");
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

    drop(client);
    server.join().await.expect("scripted server joins");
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

    let (mut client, server) = setup_streaming_test(frames).await.expect("scripted server");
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

    drop(client);
    server.join().await.expect("scripted server joins");
}

#[tokio::test]
async fn stream_overflow_yields_one_error_then_fuses() {
    let frames = vec![
        push(None, &[1]),
        push(None, &[2]),
        reply(TEST_CID, &[10]),
        terminator(Some(TEST_CID)),
    ];
    let (mut client, server) = setup_streaming_test(frames).await.expect("scripted server");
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

    drop(client);
    server.join().await.expect("scripted server joins");
}

#[tokio::test]
async fn stream_reports_a_closed_sink() {
    let frames = vec![push(None, &[1])];
    let (mut client, server) = setup_streaming_test(frames).await.expect("scripted server");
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

    drop(client);
    server.join().await.expect("scripted server joins");
}

#[tokio::test]
async fn stream_refuses_to_start_with_a_retained_packet() {
    let frames = vec![push(None, &[1])];
    let (mut client, server) = setup_streaming_test(frames).await.expect("scripted server");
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

    drop(client);
    server.join().await.expect("scripted server joins");
}

#[tokio::test]
async fn routed_stream_supports_typed_with() {
    let frames = vec![reply(TEST_CID, &[10]), terminator(None)];
    let (mut client, server) = setup_streaming_test(frames).await.expect("scripted server");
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

    drop(client);
    server.join().await.expect("scripted server joins");
}

/// Build a client over an arbitrary in-memory transport.
fn client_over_stream<T>(stream: T) -> WireframeClient<BincodeSerializer, T>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let codec = ClientCodecConfig::default();
    WireframeClient {
        framed: Framed::new(stream, crate::client::runtime::client_framing(&codec)),
        serializer: BincodeSerializer,
        codec,
        connection_state: None,
        on_disconnect: None,
        on_error: None,
        request_hooks: RequestHooks::default(),
        tracing_config: TracingConfig::default(),
        correlation_counter: AtomicU64::new(1),
        // The fixture drives raw frame paths, so it installs no assembly layer.
        assembly: ClientAssembly::new(None, None, None, codec.max_frame_length_value()),
    }
}

/// Serialize a test frame for an in-memory transport.
fn serialize(frame: &TestStreamEnvelope) -> Bytes {
    Bytes::from(
        BincodeSerializer
            .serialize(frame)
            .expect("test frame serializes"),
    )
}

/// Write a burst of pushes and the reply, then signal the test.
async fn write_burst(server_io: DuplexStream, pushes: usize, ready: std::sync::Arc<Notify>) {
    let mut framed = Framed::new(server_io, LengthDelimitedCodec::new());
    // Consume the request before writing the burst.
    let _request = framed.next().await;
    for index in 0..pushes {
        let payload = u8::try_from(index).expect("burst index fits a byte");
        if framed
            .send(serialize(&push(None, &[payload])))
            .await
            .is_err()
        {
            return;
        }
    }
    framed
        .send(serialize(&reply(TEST_CID, &[9])))
        .await
        .expect("reply send");
    ready.notify_one();
}

#[tokio::test]
async fn a_burst_beyond_the_per_poll_budget_yields_the_executor() {
    const PUSH_BURST: usize = MAX_ROUTED_FRAMES_PER_POLL + 6;
    let (client_io, server_io) = duplex(64 * 1024);
    let ready = std::sync::Arc::new(Notify::new());
    let writer = tokio::spawn(write_burst(
        server_io,
        PUSH_BURST,
        std::sync::Arc::clone(&ready),
    ));

    let mut client = client_over_stream(client_io);
    let (mut router, mut sink) = router(PUSH_BURST + 1);
    let mut stream = client
        .call_streaming_routed::<TestStreamEnvelope, _>(request(TEST_CID), &mut router)
        .await
        .expect("routed stream");

    timeout(std::time::Duration::from_secs(5), ready.notified())
        .await
        .expect("the writer finishes its burst");
    let wake_flag = Arc::new(WakeFlag(AtomicBool::new(false)));
    let waker = futures::task::waker(Arc::clone(&wake_flag));
    let mut context = Context::from_waker(&waker);

    assert!(
        matches!(Pin::new(&mut stream).poll_next(&mut context), Poll::Pending),
        "the first poll consumes the budget and yields"
    );
    assert!(
        wake_flag.0.load(Ordering::SeqCst),
        "the budget exit must request another poll"
    );
    assert_eq!(
        drain(&mut sink),
        MAX_ROUTED_FRAMES_PER_POLL,
        "exactly the budget is consumed before yielding"
    );

    match Pin::new(&mut stream).poll_next(&mut context) {
        Poll::Ready(Some(Ok(frame))) => {
            assert_eq!(frame.payload, vec![9], "the reply follows the burst");
        }
        other => panic!("expected the reply after the burst, got {other:?}"),
    }
    assert_eq!(
        drain(&mut sink),
        PUSH_BURST - MAX_ROUTED_FRAMES_PER_POLL,
        "the remaining pushes are delivered before the reply"
    );

    writer.await.expect("writer task");
}

/// Records whether a stream asked to be polled again.
struct WakeFlag(AtomicBool);

impl futures::task::ArcWake for WakeFlag {
    fn wake_by_ref(arc_self: &Arc<Self>) { arc_self.0.store(true, Ordering::SeqCst); }
}

/// Drain every currently queued sink item and count it.
fn drain<P>(sink: &mut mpsc::Receiver<P>) -> usize {
    let mut count = 0;
    while sink.try_recv().is_ok() {
        count += 1;
    }
    count
}
