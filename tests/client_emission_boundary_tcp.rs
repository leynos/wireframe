//! Real-socket characterization of the client's outbound framing boundary.
//!
//! A raw TCP peer reads the exact bytes the client writes, so the assertions
//! compare against layouts built by hand rather than by the codec under test.
//! The client has no single codec driver yet (ADR 010, roadmap follow-on); this
//! suite pins the current four emission sites so the refactor that gives it one
//! must keep them green.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

#[path = "common/boundary_harness.rs"]
mod boundary_harness;

use std::{future::Future, net::SocketAddr, num::NonZeroUsize, time::Duration};

use boundary_harness::{
    EVENT_TIMEOUT,
    FIXED_HEADER_LEN,
    ReadFrame,
    encode_default_frame,
    encode_fixed_header_frame,
    parse_fixed_header,
    read_default_frame_or_eof,
    read_fixed_frame_or_eof,
    read_n_or_eof,
    serialize_envelope,
    spawn_server,
    stop,
};
use bytes::Bytes;
use pretty_assertions::assert_eq;
use tokio::{
    io::AsyncWriteExt,
    net::{TcpListener, TcpStream},
    task::JoinHandle,
    time::timeout,
};
use wireframe::{
    app::{Envelope, ResponseHandler, WireframeApp},
    client::{FrameCorrelation, MultiplexConfig, SendStreamingConfig, WireframeClient, multiplex},
    codec::examples::{FixedHeaderFrame, FixedHeaderFrameCodec},
    correlation::CorrelatableFrame,
    fragment::{FragmentHeader, FragmentationConfig, decode_fragment_payload},
    response::Response,
    serializer::{BincodeSerializer, Serializer},
};
use wireframe_testing::TestResult;

/// Route every scenario targets.
const ROUTE: u32 = 11;
/// Correlation identifier used by the multiplex exchange and server round trip.
const CORRELATION: u64 = 7;
/// Frame budget that splits a large client message into three fragments.
const FRAGMENT_BUDGET: usize = 96;
/// Logical message cap for a fragmented client send.
const MESSAGE_CAP: usize = 4096;

/// Multiplex adapter over the fixed header's transaction identifier.
#[derive(Clone, Copy)]
struct FixedHeaderIds;

impl FrameCorrelation for FixedHeaderIds {
    type Frame = FixedHeaderFrame;
    type Key = u32;

    fn stamp_key(&self, frame: &mut FixedHeaderFrame, key: &u32) { frame.transaction_id = *key; }

    fn reply_key(&self, frame: &FixedHeaderFrame) -> Option<u32> { Some(frame.transaction_id) }
}

/// Accept one raw peer connection and run `behaviour` over it.
async fn spawn_peer<F, Fut, T>(behaviour: F) -> TestResult<(SocketAddr, JoinHandle<TestResult<T>>)>
where
    F: FnOnce(TcpStream) -> Fut + Send + 'static,
    Fut: Future<Output = TestResult<T>> + Send + 'static,
    T: Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let task = tokio::spawn(async move {
        let (stream, _) = listener
            .accept()
            .await
            .map_err(|error| format!("peer accept failed: {error}"))?;
        behaviour(stream).await
    });
    Ok((addr, task))
}

/// Join a peer task within the boundary timeout.
async fn join_peer<T: Send + 'static>(task: JoinHandle<TestResult<T>>) -> TestResult<T> {
    timeout(EVENT_TIMEOUT, task).await??
}

/// Build a fragmentation configuration and its payload cap.
fn fragmentation() -> TestResult<(FragmentationConfig, usize)> {
    let message_cap = NonZeroUsize::new(MESSAGE_CAP).ok_or("message cap must be non-zero")?;
    let config = FragmentationConfig::for_frame_budget(
        FRAGMENT_BUDGET,
        message_cap,
        Duration::from_secs(30),
    )
    .ok_or("frame budget must accommodate fragmentation")?;
    Ok((config, config.fragment_payload_cap.get()))
}

/// Read one default frame from a raw peer and check its bytes.
async fn read_default_wire(stream: &mut TcpStream) -> TestResult<ReadFrame> {
    read_default_frame_or_eof(stream)
        .await?
        .ok_or_else(|| "the client closed without writing a frame".into())
}

/// Rebuild the wire bytes expected for one decoded fragment.
fn encode_fragment_wire(
    header: FragmentHeader,
    chunk: &[u8],
    frame: &ReadFrame,
) -> TestResult<Vec<u8>> {
    let encoded = wireframe::fragment::encode_fragment_payload(header, chunk)?;
    let expected = serialize_envelope(ROUTE, Some(CORRELATION), &encoded)?;
    if frame.fixed.is_some() {
        encode_fixed_header_frame(&expected, 0)
    } else {
        encode_default_frame(&expected)
    }
}

/// Read one fixed-header frame from a raw peer.
async fn read_fixed_wire(stream: &mut TcpStream) -> TestResult<ReadFrame> {
    read_fixed_frame_or_eof(stream)
        .await?
        .ok_or_else(|| "the client closed without writing a frame".into())
}

/// Collect fragments from a raw peer until the final one arrives.
async fn collect_fragments(mut stream: TcpStream) -> TestResult<Vec<(FragmentHeader, Vec<u8>)>> {
    let mut fragments = Vec::new();
    loop {
        let frame = read_default_wire(&mut stream).await?;
        let (envelope, consumed) = BincodeSerializer.deserialize::<Envelope>(&frame.payload)?;
        assert_eq!(consumed, frame.payload.len(), "each frame is one envelope");
        let (header, chunk) = decode_fragment_payload(envelope.payload_bytes())?
            .ok_or("a fragmented request must carry a fragment payload")?;
        let is_last = header.is_last_fragment();
        let encoded = encode_fragment_wire(header, chunk, &frame)?;
        assert_eq!(frame.wire, encoded, "fragment wire bytes follow the layout");
        fragments.push((header, chunk.to_vec()));
        if is_last {
            return Ok(fragments);
        }
    }
}

/// Build a server that replies with one fixed envelope.
fn reply_handler(payload: Vec<u8>) -> ResponseHandler<Envelope> {
    std::sync::Arc::new(move |_request: &Envelope, _| {
        let reply = payload.clone();
        Box::pin(async move { Response::Single(Envelope::new(ROUTE, None, reply)) })
    })
}

#[tokio::test]
async fn client_request_wire_layout_matches_serialized_envelope() -> TestResult<()> {
    let (addr, peer) =
        spawn_peer(|mut stream| async move { read_default_wire(&mut stream).await }).await?;
    let mut client = WireframeClient::builder().connect(addr).await?;
    let payload = b"request-payload".to_vec();
    client
        .send(&Envelope::new(ROUTE, Some(CORRELATION), payload.clone()))
        .await?;
    let frame = join_peer(peer).await?;

    let serialized = serialize_envelope(ROUTE, Some(CORRELATION), &payload)?;
    assert_eq!(
        frame.wire,
        encode_default_frame(&serialized)?,
        "client request wire bytes must follow the length-delimited layout"
    );
    assert_eq!(
        frame.payload, serialized,
        "the framed payload must be the serialized envelope"
    );
    Ok(())
}

#[tokio::test]
async fn client_fragmented_request_writes_ordered_fragments() -> TestResult<()> {
    let (config, cap) = fragmentation()?;
    let (addr, peer) = spawn_peer(collect_fragments).await?;
    let mut client = WireframeClient::builder()
        .max_frame_length(FRAGMENT_BUDGET)
        .fragmentation(Some(config))
        .connect(addr)
        .await?;
    let payload = vec![4_u8; cap.saturating_mul(2).saturating_add(1)];
    client
        .send(&Envelope::new(ROUTE, Some(CORRELATION), payload.clone()))
        .await?;
    let fragments = join_peer(peer).await?;

    assert_eq!(
        fragments.len(),
        3,
        "the request must arrive as three fragments"
    );
    let reassembled: Vec<u8> = fragments
        .iter()
        .flat_map(|(_, chunk)| chunk.iter().copied())
        .collect();
    assert_eq!(reassembled, payload, "the fragments reassemble the request");
    for (index, (header, _)) in fragments.iter().enumerate() {
        assert_eq!(
            usize::try_from(header.fragment_index().get())?,
            index,
            "fragment indices stay contiguous and ordered"
        );
        assert_eq!(
            header.is_last_fragment(),
            index + 1 == fragments.len(),
            "only the final fragment is marked final"
        );
    }
    Ok(())
}

#[tokio::test]
async fn client_streaming_send_writes_one_frame_per_chunk() -> TestResult<()> {
    let (addr, peer) = spawn_peer(|mut stream| async move {
        let first = read_default_wire(&mut stream).await?;
        let second = read_default_wire(&mut stream).await?;
        Ok::<_, wireframe_testing::TestError>((first, second))
    })
    .await?;
    let mut client = WireframeClient::builder().connect(addr).await?;
    let header = b"HD";
    let body = b"abcdefgh";
    let outcome = client
        .send_streaming(
            header,
            body.as_slice(),
            SendStreamingConfig::default().with_chunk_size(4),
        )
        .await?;
    let (first, second) = join_peer(peer).await?;

    assert_eq!(outcome.frames_sent(), 2, "two chunks make two frames");
    let mut first_payload = header.to_vec();
    first_payload.extend_from_slice(b"abcd");
    let mut second_payload = header.to_vec();
    second_payload.extend_from_slice(b"efgh");
    assert_eq!(
        first.wire,
        encode_default_frame(&first_payload)?,
        "the first streaming frame carries the header and chunk"
    );
    assert_eq!(
        second.wire,
        encode_default_frame(&second_payload)?,
        "the second streaming frame carries the header and chunk"
    );
    Ok(())
}

#[tokio::test]
async fn client_fixed_header_request_keeps_the_native_header() -> TestResult<()> {
    let (addr, peer) =
        spawn_peer(|mut stream| async move { read_fixed_wire(&mut stream).await }).await?;
    let mut client = WireframeClient::builder()
        .with_codec(FixedHeaderFrameCodec::new(1024))
        .connect(addr)
        .await?;
    let payload = b"fixed";
    client
        .send(&Envelope::new(ROUTE, Some(CORRELATION), payload.to_vec()))
        .await?;
    let frame = join_peer(peer).await?;

    let serialized = serialize_envelope(ROUTE, Some(CORRELATION), payload)?;
    assert_eq!(
        frame.wire,
        encode_fixed_header_frame(&serialized, 0)?,
        "the fixed header wraps the serialized envelope"
    );
    assert_eq!(
        frame.payload, serialized,
        "the payload is unchanged by framing"
    );
    let header = frame
        .fixed
        .ok_or("a fixed-header frame must expose its parsed header")?;
    assert_eq!(header.transaction_id, 0, "wrapped payloads carry id zero");
    assert_eq!(
        usize::try_from(header.payload_len)?,
        serialized.len(),
        "payload length field"
    );
    assert_eq!(
        usize::try_from(header.frame_len)?,
        serialized.len() + FIXED_HEADER_LEN,
        "frame length field"
    );
    assert_eq!(header.reserved, 0, "reserved header bytes stay zero");
    Ok(())
}

#[tokio::test]
async fn multiplexed_call_payload_uses_fixed_header_framing() -> TestResult<()> {
    let key = 7_u32;
    let (addr, peer) = spawn_peer(move |mut stream| async move {
        let header_bytes = read_n_or_eof(&mut stream, FIXED_HEADER_LEN)
            .await?
            .ok_or("the peer closed before the request header")?;
        let header = parse_fixed_header(&header_bytes)?;
        let payload_len = usize::try_from(header.payload_len)?;
        let payload = read_n_or_eof(&mut stream, payload_len)
            .await?
            .ok_or("the peer closed inside the request payload")?;
        let mut wire = header_bytes;
        wire.extend_from_slice(&payload);
        assert_eq!(
            wire,
            encode_fixed_header_frame(b"ping", key)?,
            "multiplex request wire bytes"
        );
        assert_eq!(payload, b"ping".to_vec(), "payload unchanged by framing");
        assert_eq!(header.transaction_id, key, "the adapter stamps the key");
        assert_eq!(
            usize::try_from(header.payload_len)?,
            4,
            "payload length field"
        );
        assert_eq!(
            usize::try_from(header.frame_len)?,
            FIXED_HEADER_LEN + 4,
            "frame length field"
        );
        assert_eq!(header.reserved, 0, "reserved header bytes stay zero");
        stream
            .write_all(&encode_fixed_header_frame(b"pong", key)?)
            .await?;
        Ok(())
    })
    .await?;
    let stream = TcpStream::connect(addr).await?;
    let (handle, driver) = multiplex(
        stream,
        FixedHeaderFrameCodec::new(1024),
        FixedHeaderIds,
        MultiplexConfig::default(),
    );
    let driver_task = tokio::spawn(async move { driver.run().await });
    let call_handle = handle.clone();
    let call = tokio::spawn(async move {
        call_handle
            .call_payload(key, Bytes::from_static(b"ping"))
            .await
    });
    let reply = timeout(EVENT_TIMEOUT, call).await???;
    assert_eq!(reply.payload, Bytes::from_static(b"pong"), "reply payload");
    assert_eq!(reply.transaction_id, key, "reply key");
    join_peer(peer).await?;
    handle.close();
    timeout(EVENT_TIMEOUT, driver_task).await???;
    Ok(())
}

#[tokio::test]
async fn client_request_round_trips_against_the_default_server() -> TestResult<()> {
    let app = WireframeApp::<BincodeSerializer, (), Envelope>::new()?
        .route_response(ROUTE, reply_handler(b"server-reply".to_vec()))?;
    let (addr, shutdown) = spawn_server(app).await?;
    let mut client = WireframeClient::builder().connect(addr).await?;
    client
        .send(&Envelope::new(ROUTE, Some(CORRELATION), b"plain".to_vec()))
        .await?;
    let reply: Envelope = timeout(EVENT_TIMEOUT, client.receive()).await??;
    assert_eq!(
        reply.payload_bytes(),
        b"server-reply",
        "server reply payload"
    );
    assert_eq!(
        reply.correlation_id(),
        Some(CORRELATION),
        "server reply correlation"
    );
    drop(client);
    stop(&shutdown).await
}
