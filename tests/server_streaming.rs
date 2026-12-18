//! End-to-end server streaming through the integrated connection actor.
//!
//! Each scenario starts a real [`WireframeServer`] and connects a
//! [`WireframeClient`] through the test harness, so handler responses travel
//! the same path as production traffic: handler → deferred body → connection
//! actor → frame pipeline → codec → socket.
//!
//! [`WireframeServer`]: wireframe::server::WireframeServer
//! [`WireframeClient`]: wireframe::client::WireframeClient
#![cfg(not(loom))]
#![forbid(unsafe_code)]

#[path = "fixtures/client_streaming/types.rs"]
mod stream_types;

#[path = "common/server_streaming_assertions.rs"]
mod streaming_assertions;

#[path = "common/server_streaming_pair.rs"]
mod streaming_pair;

use std::sync::{
    Arc,
    Mutex,
    atomic::{AtomicUsize, Ordering},
};

use bytes::Bytes;
use serial_test::serial;
use stream_types::{CorrelationId, MessageId, Payload, StreamTestEnvelope};
use streaming_assertions::{
    assert_active_connections,
    assert_recorded_stream,
    assert_streamed_frames,
    assert_teardown_once,
    assert_terminator_mismatch,
    assert_unit_route_reply,
};
use streaming_pair::{decode_recorded, request_for, run_streaming_case, terminator_bytes};
use wireframe::app::{Envelope, Packet};
use wireframe_testing::TestResult;

/// Route identifier for a handler that streams frames from a lazy stream.
const STREAM_ROUTE: u32 = 10;
/// Route identifier for a handler that spawns a channel producer.
const SPAWNED_ROUTE: u32 = 11;
/// Route identifier for a unit handler that echoes the request payload.
const UNIT_ROUTE: u32 = 12;
/// Maximum frame length shared by the paired client and server.
const MAX_FRAME_LENGTH: usize = 2048;

/// Shared observations recorded across one paired server connection.
#[derive(Default)]
struct Observations {
    /// Payload bytes seen by the protocol `before_send` hook, in send order.
    sent_payloads: Mutex<Vec<Vec<u8>>>,
    /// Number of times the application teardown hook ran.
    teardowns: AtomicUsize,
}

impl Observations {
    /// Record one frame observed by the protocol hook.
    fn record_send(&self, frame: &Bytes) {
        self.sent_payloads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(frame.to_vec());
    }

    /// Return the recorded payload bytes in send order.
    fn sent_payloads(&self) -> Vec<Vec<u8>> {
        self.sent_payloads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Count the teardown hooks that have run.
    fn teardown_count(&self) -> usize { self.teardowns.load(Ordering::SeqCst) }
}

/// A streamed route emits ordered, correlated frames and one terminator.
#[tokio::test]
#[serial]
async fn streaming_route_sends_ordered_correlated_frames() -> TestResult {
    let observations = Arc::new(Observations::default());
    let correlation = CorrelationId::new(41);
    run_streaming_case(&observations, None, async move |case, observed| {
        let frames = case
            .collect_stream(request_for(STREAM_ROUTE, Some(correlation)))
            .await?;

        let expected: [&[u8]; 3] = [&[1], &[2], &[3]];
        assert_streamed_frames(&frames, &expected, correlation, "streamed");
        assert_active_connections(1);

        let recorded: Vec<Envelope> = observed
            .sent_payloads()
            .iter()
            .map(|frame| decode_recorded(frame))
            .collect::<TestResult<Vec<Envelope>>>()?;
        let expected_terminator = decode_recorded(&terminator_bytes(None)?)?;
        assert_recorded_stream(&recorded, 3, &expected_terminator, correlation);

        case.pair.shutdown().await?;
        assert_teardown_once(observed);
        assert_active_connections(0);
        Ok(())
    })
    .await
}

/// A spawned producer streams channel frames through the same actor path.
#[tokio::test]
#[serial]
async fn spawned_producer_route_streams_correlated_frames() -> TestResult {
    let observations = Arc::new(Observations::default());
    let correlation = CorrelationId::new(57);
    run_streaming_case(&observations, None, async move |case, observed| {
        let frames = case
            .collect_stream(request_for(SPAWNED_ROUTE, Some(correlation)))
            .await?;

        let expected: [&[u8]; 2] = [&[7], &[8]];
        assert_streamed_frames(&frames, &expected, correlation, "producer");

        let recorded: Vec<Envelope> = observed
            .sent_payloads()
            .iter()
            .map(|frame| decode_recorded(frame))
            .collect::<TestResult<Vec<Envelope>>>()?;
        // The adapter writes the protocol's terminator unchanged, so the
        // recorded frame decodes to the frame `stream_end_frame` built.
        let terminator = decode_recorded(&terminator_bytes(None)?)?;
        assert_recorded_stream(&recorded, 2, &terminator, correlation);

        case.pair.shutdown().await?;
        assert_teardown_once(observed);
        Ok(())
    })
    .await
}

/// A terminator stamped for another request fails the stream instead of
/// completing it.
#[tokio::test]
#[serial]
async fn streamed_route_rejects_a_foreign_terminator() -> TestResult {
    let observations = Arc::new(Observations::default());
    let foreign = CorrelationId::new(0);
    let correlation = CorrelationId::new(41);
    run_streaming_case(&observations, Some(foreign), async move |case, observed| {
        let (frames, error) = case
            .collect_stream_error(request_for(STREAM_ROUTE, Some(correlation)))
            .await?;

        let expected: [&[u8]; 3] = [&[1], &[2], &[3]];
        assert_streamed_frames(&frames, &expected, correlation, "streamed");
        assert_terminator_mismatch(correlation, foreign, &error);

        case.pair.shutdown().await?;
        assert_teardown_once(observed);
        Ok(())
    })
    .await
}

/// A unit route replies once, without a stream terminator.
#[tokio::test]
#[serial]
async fn unit_route_sends_exactly_one_reply() -> TestResult {
    let observations = Arc::new(Observations::default());
    let correlation = CorrelationId::new(63);
    let request = StreamTestEnvelope {
        id: MessageId::new(UNIT_ROUTE),
        correlation_id: Some(correlation),
        payload: Payload::new(vec![0xab]),
    };
    run_streaming_case(&observations, None, async move |case, observed| {
        let reply: StreamTestEnvelope = case.pair.client_mut()?.call(&request).await?;

        let recorded = observed.sent_payloads();
        let recorded_route = recorded
            .first()
            .map(|frame| decode_recorded(frame))
            .transpose()?
            .map(|envelope| envelope.id());
        assert_unit_route_reply(&reply, correlation, recorded.len(), recorded_route);

        case.pair.shutdown().await?;
        assert_teardown_once(observed);
        Ok(())
    })
    .await
}
