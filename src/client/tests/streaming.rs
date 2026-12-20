//! Unit tests for client streaming response APIs.

use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use rstest::rstest;
use tokio::net::TcpListener;
use tokio_util::codec::{Framed, LengthDelimitedCodec};

use super::streaming_infra::{
    CorrelationId,
    MessageId,
    Payload,
    TestServer,
    TestStreamEnvelope,
    correlation_id,
    run_scripted_stream,
    spawn_malformed_server,
    spawn_mismatch_server,
    spawn_test_server,
};
use crate::{
    client::ClientError,
    correlation::CorrelatableFrame,
    serializer::{BincodeSerializer, Serializer},
    testkit::TestResult,
};

/// Verify a stream yields exactly one data frame with the expected payload
/// and then terminates cleanly.
async fn verify_single_frame_stream<S>(mut stream: S, expected_payload: Vec<u8>) -> TestResult
where
    S: StreamExt<Item = Result<TestStreamEnvelope, ClientError>> + Unpin,
{
    let frame = stream
        .next()
        .await
        .ok_or("stream ended before yielding a data frame")??;
    if frame.payload != expected_payload {
        return Err(format!(
            "stream payload mismatch: got {:?}, expected {:?}",
            frame.payload, expected_payload
        )
        .into());
    }

    let end = stream.next().await;
    if end.is_some() {
        return Err("stream should terminate after one data frame".into());
    }
    Ok(())
}

#[rstest]
#[tokio::test]
async fn response_stream_yields_data_frames_in_order(correlation_id: CorrelationId) -> TestResult {
    let cid = correlation_id;
    let frames = vec![
        TestStreamEnvelope::data(MessageId::new(1), cid, Payload::new(vec![10])),
        TestStreamEnvelope::data(MessageId::new(2), cid, Payload::new(vec![20])),
        TestStreamEnvelope::data(MessageId::new(3), cid, Payload::new(vec![30])),
        TestStreamEnvelope::terminator(cid),
    ];

    run_scripted_stream(frames, |mut client| async move {
        let request = TestStreamEnvelope::data(MessageId::new(99), cid, Payload::new(vec![]));
        let mut stream = client
            .call_streaming::<TestStreamEnvelope>(request)
            .await
            .expect("call_streaming should succeed");

        let mut received = Vec::new();
        while let Some(result) = stream.next().await {
            received.push(result.expect("data frame should be Ok"));
        }
        drop(stream);

        assert_eq!(received.len(), 3, "three data frames");
        assert_eq!(
            received.first().expect("frame 0").payload,
            vec![10],
            "first payload"
        );
        assert_eq!(
            received.get(1).expect("frame 1").payload,
            vec![20],
            "second payload"
        );
        assert_eq!(
            received.get(2).expect("frame 2").payload,
            vec![30],
            "third payload"
        );

        Ok(())
    })
    .await
}

#[rstest]
#[tokio::test]
async fn response_stream_terminates_on_terminator(correlation_id: CorrelationId) -> TestResult {
    let cid = correlation_id;
    let frames = vec![
        TestStreamEnvelope::data(MessageId::new(1), cid, Payload::new(vec![1])),
        TestStreamEnvelope::terminator(cid),
    ];

    run_scripted_stream(frames, |mut client| async move {
        let request = TestStreamEnvelope::data(MessageId::new(99), cid, Payload::new(vec![]));
        let mut stream = client
            .call_streaming::<TestStreamEnvelope>(request)
            .await
            .expect("call_streaming");

        // First item is the data frame.
        let first = stream.next().await.expect("should yield one data frame");
        assert!(first.is_ok(), "data frame must be Ok");

        // Mid-stream, before the terminator is polled, the stream must report
        // that it has not terminated (guards the `is_terminated` false polarity).
        assert!(!stream.is_terminated(), "stream not terminated mid-stream");

        // Second poll returns None (terminator consumed).
        let second = stream.next().await;
        assert!(second.is_none(), "terminator must end stream");

        // Subsequent polls also return None.
        let third = stream.next().await;
        assert!(third.is_none(), "stream must stay ended");

        assert!(stream.is_terminated(), "stream must be terminated");
        drop(stream);

        Ok(())
    })
    .await
}

#[rstest]
#[tokio::test]
async fn response_stream_validates_correlation_id(correlation_id: CorrelationId) -> TestResult {
    let wrong_cid = CorrelationId::new(correlation_id.get() + 999);
    let server = spawn_mismatch_server(wrong_cid).await?;
    server
        .run_with_client(|mut client| async move {
            let mut request =
                TestStreamEnvelope::data(MessageId::new(99), correlation_id, Payload::new(vec![]));
            request.set_correlation_id(Some(correlation_id.get()));

            let mut stream = client
                .call_streaming::<TestStreamEnvelope>(request)
                .await
                .expect("call_streaming");

            let result = stream.next().await;
            match result {
                Some(Err(ClientError::StreamCorrelationMismatch { expected, received })) => {
                    assert_eq!(expected, Some(correlation_id.get()), "expected cid");
                    assert_eq!(received, Some(wrong_cid.get()), "received cid");
                }
                other => panic!("expected StreamCorrelationMismatch, got {other:?}"),
            }

            // After a correlation mismatch, the stream should be marked terminated
            // and yield no further items.
            assert!(stream.is_terminated(), "stream terminated after mismatch");

            let next = stream.next().await;
            assert!(next.is_none(), "no items after mismatch");
            drop(stream);

            Ok(())
        })
        .await
}

#[rstest]
#[tokio::test]
async fn response_stream_handles_empty_stream(correlation_id: CorrelationId) -> TestResult {
    let cid = correlation_id;
    let frames = vec![TestStreamEnvelope::terminator(cid)];

    run_scripted_stream(frames, |mut client| async move {
        let request = TestStreamEnvelope::data(MessageId::new(99), cid, Payload::new(vec![]));
        let mut stream = client
            .call_streaming::<TestStreamEnvelope>(request)
            .await
            .expect("call_streaming");

        // Stream should immediately return None (only terminator was sent).
        let first = stream.next().await;
        assert!(first.is_none(), "empty stream must yield None");
        drop(stream);

        Ok(())
    })
    .await
}

#[rstest]
#[tokio::test]
async fn response_stream_handles_connection_close(correlation_id: CorrelationId) -> TestResult {
    let cid = correlation_id;
    let frames = vec![
        TestStreamEnvelope::data(MessageId::new(1), cid, Payload::new(vec![10])),
        TestStreamEnvelope::data(MessageId::new(2), cid, Payload::new(vec![20])),
    ];

    let server = spawn_test_server(frames, true).await?;
    server
        .run_with_client(|mut client| async move {
            let request = TestStreamEnvelope::data(MessageId::new(99), cid, Payload::new(vec![]));
            let mut stream = client
                .call_streaming::<TestStreamEnvelope>(request)
                .await
                .expect("call_streaming");

            // Should receive the two data frames.
            let first = stream.next().await.expect("first frame").expect("Ok");
            assert_eq!(first.payload, vec![10], "first frame payload");
            let second = stream.next().await.expect("second frame").expect("Ok");
            assert_eq!(second.payload, vec![20], "second frame payload");

            // Next poll should return an error (connection closed without terminator).
            let third = stream.next().await;
            assert!(
                matches!(third, Some(Err(ClientError::Wireframe(_)))),
                "transport error on disconnect"
            );
            drop(stream);

            Ok(())
        })
        .await
}

#[rstest]
#[tokio::test]
async fn response_stream_surfaces_decode_error(correlation_id: CorrelationId) -> TestResult {
    let server = spawn_malformed_server().await?;
    server
        .run_with_client(|mut client| async move {
            let request =
                TestStreamEnvelope::data(MessageId::new(99), correlation_id, Payload::new(vec![]));
            let mut stream = client
                .call_streaming::<TestStreamEnvelope>(request)
                .await
                .expect("call_streaming");

            // First poll should yield a decode error.
            let first = stream.next().await;
            assert!(
                matches!(first, Some(Err(ClientError::Wireframe(_)))),
                "decode error must surface"
            );

            // After a decode failure the stream should be terminated.
            assert!(stream.is_terminated(), "terminated after decode error");
            let second = stream.next().await;
            assert!(second.is_none(), "no items after decode error");
            drop(stream);

            Ok(())
        })
        .await
}

#[rstest]
#[tokio::test]
async fn call_streaming_sends_request_and_returns_stream(
    correlation_id: CorrelationId,
) -> TestResult {
    let cid = correlation_id;
    let frames = vec![
        TestStreamEnvelope::data(MessageId::new(1), cid, Payload::new(vec![77])),
        TestStreamEnvelope::terminator(cid),
    ];

    run_scripted_stream(frames, |mut client| async move {
        // Use explicit correlation ID so server response matches.
        let request = TestStreamEnvelope::data(MessageId::new(99), cid, Payload::new(vec![]));
        let stream = client
            .call_streaming::<TestStreamEnvelope>(request)
            .await
            .expect("call_streaming");

        assert_eq!(stream.correlation_id(), cid.get(), "stream correlation id");
        verify_single_frame_stream(stream, vec![77]).await?;

        Ok(())
    })
    .await
}

#[rstest]
#[tokio::test]
async fn call_streaming_auto_generates_correlation_id() -> TestResult {
    // This server echoes frames with matching CID, so we need a smarter
    // server that captures the request's CID and uses it in the response.
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;

    let server = TestServer::from_handle(
        addr,
        tokio::spawn(async move {
            let Ok((tcp, _)) = listener.accept().await else {
                return;
            };
            let mut transport = Framed::new(tcp, LengthDelimitedCodec::new());

            // Read request, extract correlation ID.
            if let Some(Ok(req_bytes)) = transport.next().await {
                let Ok((req, _)) = BincodeSerializer.deserialize::<TestStreamEnvelope>(&req_bytes)
                else {
                    return;
                };
                let Some(cid) = req.correlation_id() else {
                    return;
                };

                // Send one data frame + terminator with matching CID.
                let data = TestStreamEnvelope::data(
                    MessageId::new(1),
                    CorrelationId::new(cid),
                    Payload::new(vec![42]),
                );
                let Ok(encoded) = BincodeSerializer.serialize(&data) else {
                    return;
                };
                drop(transport.send(Bytes::from(encoded)).await);

                let term = TestStreamEnvelope::terminator(CorrelationId::new(cid));
                let Ok(term_bytes) = BincodeSerializer.serialize(&term) else {
                    return;
                };
                drop(transport.send(Bytes::from(term_bytes)).await);
            }
        }),
    );

    server
        .run_with_client(|mut client| async move {
            // Send request without explicit correlation ID.
            let request = TestStreamEnvelope {
                id: 99,
                correlation_id: None,
                payload: vec![],
            };

            let mut stream = client
                .call_streaming::<TestStreamEnvelope>(request)
                .await
                .expect("call_streaming");

            // Verify the auto-generated correlation ID is positive.
            assert!(stream.correlation_id() > 0, "auto-generated correlation id");

            let frame = stream.next().await.expect("data frame").expect("Ok");
            assert_eq!(frame.payload, vec![42], "frame payload");

            let end = stream.next().await;
            assert!(end.is_none(), "stream must end");
            drop(stream);

            Ok(())
        })
        .await
}

#[rstest]
#[tokio::test]
async fn receive_streaming_works_with_pre_sent_request(
    correlation_id: CorrelationId,
) -> TestResult {
    let cid = correlation_id;
    let frames = vec![
        TestStreamEnvelope::data(MessageId::new(1), cid, Payload::new(vec![55])),
        TestStreamEnvelope::terminator(cid),
    ];

    run_scripted_stream(frames, |mut client| async move {
        // Send the request manually via send_envelope.
        let request = TestStreamEnvelope::data(MessageId::new(99), cid, Payload::new(vec![]));
        let sent_cid = client.send_envelope(request).await.expect("send");

        // Use receive_streaming to consume the response.
        let stream = client.receive_streaming::<TestStreamEnvelope>(sent_cid);
        verify_single_frame_stream(stream, vec![55]).await?;

        Ok(())
    })
    .await
}
