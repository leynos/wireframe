//! Shared-storage wire capture over a real loopback TCP connection.
//!
//! The server replies over one connection to two correlated requests: a small
//! reply that passes through unfragmented, then a reply one byte past the
//! fragment cap that must cross several frames. Each raw frame is decoded and
//! checked independently of the production fragment decoder, and the exact
//! bytes are pinned to the pre-change wire output so a storage change cannot
//! shift encoding, identifiers, or ordering.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

#[path = "common/server_harness.rs"]
mod server_harness;

use std::{net::SocketAddr, num::NonZeroUsize, sync::Arc, time::Duration};

use bincode::{borrow_decode_from_slice, config};
use server_harness::{EVENT_TIMEOUT, read_frame, spawn_server, stop};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};
use wireframe::{
    app::{Envelope, Handler, Packet, WireframeApp},
    byte_order::{read_network_u16, write_network_u32},
    correlation::CorrelatableFrame,
    fragment::{FRAGMENT_MAGIC, FragmentHeader, FragmentationConfig, MessageId},
    serializer::{BincodeSerializer, Serializer},
    server::ServerShutdown,
};
use wireframe_testing::TestResult;

/// Route identifier the echo application answers on.
const ROUTE_ID: u32 = 42;
/// Frame budget used for the fragmentation configuration.
const FRAME_BUDGET: usize = 96;
/// Small reply payload sent first, in bytes.
const SMALL_LEN: usize = 8;
/// Correlation stamped on the first request.
const FIRST_CORRELATION: u64 = 11;
/// Correlation stamped on the second request.
const SECOND_CORRELATION: u64 = 22;
/// Correlation stamped on the fresh connection's request.
const FRESH_CORRELATION: u64 = 33;

/// Fixed pre-change wire bytes for the first reply frame, lower-case hex,
/// including the big-endian length prefix.
const SMALL_REPLY_HEX: &str = "0000000c2a010b080102030405060708";
/// Fixed pre-change wire bytes for the second reply's first fragment frame,
/// including the big-endian length prefix.
const FIRST_FRAGMENT_HEX: &str = "000000442a01164046524147000301000000070e151c232a31383f464d545b626970777e858c939aa1a8afb6bdc4cbd2d9e0e7eef5fc030a11181f262d343b424950575e656c737a";
/// Fixed wire bytes for the second reply's second fragment frame, derived
/// from the same pre-change capture (cap 55, final byte 0x81), including the
/// big-endian length prefix.
const SECOND_FRAGMENT_HEX: &str = "0000000e2a01160a46524147000301010181";

/// Decode a lower-case hexadecimal constant into its bytes.
fn decode_hex(hex: &str) -> TestResult<Vec<u8>> {
    let (pairs, remainder) = hex.as_bytes().as_chunks::<2>();
    if !remainder.is_empty() {
        return Err("hex literals must have an even number of digits".into());
    }
    let mut bytes = Vec::with_capacity(pairs.len());
    for pair in pairs {
        let text = std::str::from_utf8(pair)?;
        bytes.push(u8::from_str_radix(text, 16)?);
    }
    Ok(bytes)
}

/// Encode bytes as lower-case hexadecimal for mismatch diagnostics.
fn encode_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(
        String::with_capacity(bytes.len() * 2),
        |mut encoded, byte| {
            write!(encoded, "{byte:02x}").expect("writing hex into a String cannot fail");
            encoded
        },
    )
}

/// Combine the big-endian header length bytes into a length.
fn read_header_len(high: u8, low: u8) -> usize { usize::from(read_network_u16([high, low])) }

/// Check one captured frame against its pinned pre-change wire bytes.
fn check_pinned_frame(payload: &[u8], expected_hex: &str, label: &str) -> TestResult {
    let length = u32::try_from(payload.len())?;
    let mut actual = write_network_u32(length).to_vec();
    actual.extend_from_slice(payload);
    let expected = decode_hex(expected_hex)?;
    if actual != expected {
        return Err(format!(
            "{label} frame must match pre-change bytes\n  actual: {}\n  expected: {expected_hex}",
            encode_hex(&actual)
        )
        .into());
    }
    Ok(())
}

/// Build the fragmentation configuration used by the server.
fn fragmentation_config() -> TestResult<FragmentationConfig> {
    let message_limit = FRAME_BUDGET
        .checked_mul(16)
        .and_then(NonZeroUsize::new)
        .ok_or("message limit overflow or zero")?;
    let config =
        FragmentationConfig::for_frame_budget(FRAME_BUDGET, message_limit, Duration::from_secs(5))
            .ok_or("frame budget must exceed fragment overhead")?;
    Ok(config)
}

/// Handler that leaves the request envelope unchanged so the service echoes it.
fn echo_handler() -> Handler<Envelope> { Arc::new(|_request: &Envelope, _| Box::pin(async {})) }

/// Spawn an echo server with fragmentation enabled.
async fn spawn_echo_server() -> TestResult<(SocketAddr, ServerShutdown)> {
    let config = fragmentation_config()?;
    let app = WireframeApp::new()?
        .buffer_capacity(FRAME_BUDGET)
        .fragmentation(Some(config))
        .route(ROUTE_ID, echo_handler())?;
    spawn_server(app).await
}

/// Write one length-delimited serialized envelope to the socket.
async fn write_envelope(client: &mut TcpStream, envelope: &Envelope) -> TestResult {
    let payload = BincodeSerializer.serialize(envelope)?;
    let length = u32::try_from(payload.len())?;
    let mut frame = write_network_u32(length).to_vec();
    frame.extend_from_slice(&payload);
    client.write_all(&frame).await?;
    Ok(())
}

/// Decode one raw frame into its envelope.
fn decode_envelope(frame: &[u8]) -> TestResult<Envelope> {
    let (envelope, consumed) = BincodeSerializer.deserialize::<Envelope>(frame)?;
    if consumed != frame.len() {
        return Err("a reply frame must hold exactly one envelope".into());
    }
    Ok(envelope)
}

/// The fragment fields decoded independently from one encoded payload.
struct InspectedFragment<'a> {
    /// Decoded header.
    header: FragmentHeader,
    /// Raw fragment bytes after the header.
    suffix: &'a [u8],
}

/// Inspect a fragment payload without using the production decoder.
fn inspect_fragment(payload: &[u8]) -> TestResult<InspectedFragment<'_>> {
    if payload.get(..FRAGMENT_MAGIC.len()) != Some(FRAGMENT_MAGIC.as_slice()) {
        return Err("a fragment payload must begin with the fragment magic".into());
    }
    let length_start = FRAGMENT_MAGIC.len();
    let length_bytes = payload
        .get(length_start..length_start + 2)
        .ok_or("fragment payload lacks its big-endian header length")?;
    let high = length_bytes
        .first()
        .copied()
        .ok_or("fragment payload lacks its header length prefix")?;
    let low = length_bytes
        .get(1)
        .copied()
        .ok_or("fragment payload lacks its header length prefix")?;
    let header_len = read_header_len(high, low);
    let header_start = length_start + 2;
    let header_end = header_start + header_len;
    let header_bytes = payload
        .get(header_start..header_end)
        .ok_or("fragment header length exceeds the payload")?;
    let (header, consumed) =
        borrow_decode_from_slice::<FragmentHeader, _>(header_bytes, config::standard())?;
    if consumed != header_len {
        return Err("fragment header length must match the decoded header".into());
    }
    let suffix = payload
        .get(header_end..)
        .ok_or("fragment suffix is missing")?;
    Ok(InspectedFragment { header, suffix })
}

/// Read one bounded reply frame from the client socket.
async fn read_reply_frame(client: &mut TcpStream) -> TestResult<Vec<u8>> {
    timeout(EVENT_TIMEOUT, read_frame(client)).await?
}

/// Identity expected on every fragment frame of one reply.
struct ReplyIdentity {
    /// Correlation identifier expected on each frame.
    correlation: Option<u64>,
    /// Message identifier expected in each fragment header.
    message_id: MessageId,
}

/// Expected shape of one fragmented reply.
struct ReplyExpectation<'a> {
    /// Raw frame payloads in read order.
    frames: &'a [Vec<u8>],
    /// Correlation and message identity for each frame.
    identity: ReplyIdentity,
    /// Expected suffix lengths per frame.
    lengths: &'a [usize],
    /// Original reply payload to recover.
    payload: &'a [u8],
}

/// Verify one fragmented reply's frames, headers, suffixes and recovery.
fn verify_reply_fragments(expectation: ReplyExpectation<'_>) -> TestResult {
    let ReplyExpectation {
        frames,
        identity,
        lengths,
        payload,
    } = expectation;
    if frames.len() != lengths.len() {
        return Err("expected one fragment frame per expected length".into());
    }
    let mut reassembled = Vec::new();
    let total = frames.len();
    for (position, frame) in frames.iter().enumerate() {
        let expected_len = lengths
            .get(position)
            .copied()
            .ok_or("missing expected fragment length")?;
        let frame_expectation = ReplyFrameExpectation {
            position,
            total,
            identity: &identity,
            expected_len,
        };
        let suffix = verify_reply_frame(frame, frame_expectation)?;
        reassembled.extend_from_slice(&suffix);
    }
    if reassembled != payload {
        return Err("concatenating fragment suffixes must recover the payload".into());
    }
    Ok(())
}

/// Expected position and identity of one reply frame.
#[derive(Clone, Copy)]
struct ReplyFrameExpectation<'a> {
    /// Zero-based fragment position.
    position: usize,
    /// Total number of frames in the reply.
    total: usize,
    /// Correlation and message identity for the reply.
    identity: &'a ReplyIdentity,
    /// Expected suffix length for this frame.
    expected_len: usize,
}

/// Check one reply frame's identity, position, last marker and suffix length.
fn verify_reply_frame(frame: &[u8], expectation: ReplyFrameExpectation<'_>) -> TestResult<Vec<u8>> {
    let ReplyFrameExpectation {
        position,
        total,
        identity,
        expected_len,
    } = expectation;
    let envelope = decode_envelope(frame)?;
    if envelope.id() != ROUTE_ID {
        return Err("every fragment frame must keep the route identifier".into());
    }
    if envelope.correlation_id() != identity.correlation {
        return Err("every fragment frame must inherit the request correlation".into());
    }
    let inspected = inspect_fragment(envelope.payload_bytes())?;
    if inspected.header.message_id() != identity.message_id {
        return Err("the fragments must share the allocated message identifier".into());
    }
    let expected_index = u32::try_from(position)?;
    if inspected.header.fragment_index().get() != expected_index {
        return Err(format!(
            "expected fragment index {expected_index}, got {}",
            inspected.header.fragment_index().get()
        )
        .into());
    }
    let is_last = position + 1 == total;
    if inspected.header.is_last_fragment() != is_last {
        return Err("only the final fragment must carry the last marker".into());
    }
    if inspected.suffix.len() != expected_len {
        return Err(format!(
            "fragment {position} must carry {expected_len} bytes, got {}",
            inspected.suffix.len()
        )
        .into());
    }
    Ok(inspected.suffix.to_vec())
}

/// Read the first reply frame and check it is the unfragmented small reply.
async fn exchange_small_reply(client: &mut TcpStream) -> TestResult<Vec<u8>> {
    let small: Vec<u8> = (0..SMALL_LEN)
        .map(|offset| u8::try_from(offset + 1).expect("small byte fits u8"))
        .collect();
    write_envelope(
        client,
        &Envelope::new(ROUTE_ID, Some(FIRST_CORRELATION), small.clone()),
    )
    .await?;
    let small_frame = read_reply_frame(client).await?;
    let small_reply = decode_envelope(&small_frame)?;
    assert_eq!(
        small_reply.id(),
        ROUTE_ID,
        "the small reply must keep its route identifier"
    );
    assert_eq!(
        small_reply.correlation_id(),
        Some(FIRST_CORRELATION),
        "the small reply must inherit the request correlation"
    );
    assert_eq!(
        small_reply.payload_bytes(),
        small.as_slice(),
        "the small reply must echo the request payload"
    );
    if small_reply.payload_bytes().get(..FRAGMENT_MAGIC.len()) == Some(FRAGMENT_MAGIC.as_slice()) {
        return Err("the small reply must pass through unfragmented".into());
    }
    Ok(small_frame)
}

/// Build the large reply payload used by the correlated and fresh requests.
fn large_payload(length: usize) -> Vec<u8> {
    (0..length)
        .map(|offset| {
            u8::try_from(offset)
                .expect("large offset fits u8")
                .wrapping_mul(7)
        })
        .collect()
}

/// Read the EOF that follows a client half-close.
async fn expect_eof(client: &mut TcpStream, label: &str) -> TestResult {
    client.shutdown().await?;
    let mut tail = [0_u8; 16];
    let read = timeout(EVENT_TIMEOUT, client.read(&mut tail)).await??;
    assert_eq!(read, 0, "{label} must reach EOF after the half-close");
    Ok(())
}

/// The two correlated replies preserve wire bytes, headers, and payload order.
#[tokio::test]
async fn correlated_replies_keep_wire_bytes_and_fragment_order() -> TestResult {
    let cap = fragmentation_config()?.fragment_payload_cap.get();
    let (addr, shutdown) = spawn_echo_server().await?;
    let mut client = TcpStream::connect(addr).await?;

    let small_frame = exchange_small_reply(&mut client).await?;
    let large = large_payload(cap + 1);
    write_envelope(
        &mut client,
        &Envelope::new(ROUTE_ID, Some(SECOND_CORRELATION), large.clone()),
    )
    .await?;

    let first_frame = read_reply_frame(&mut client).await?;
    let second_frame = read_reply_frame(&mut client).await?;
    check_pinned_frame(&small_frame, SMALL_REPLY_HEX, "small reply")?;
    check_pinned_frame(&first_frame, FIRST_FRAGMENT_HEX, "first fragment")?;
    check_pinned_frame(&second_frame, SECOND_FRAGMENT_HEX, "second fragment")?;

    let frames = [first_frame, second_frame];
    verify_reply_fragments(ReplyExpectation {
        frames: &frames,
        identity: ReplyIdentity {
            correlation: Some(SECOND_CORRELATION),
            message_id: MessageId::new(1),
        },
        lengths: &[cap, 1],
        payload: &large,
    })?;

    expect_eof(&mut client, "the correlated connection").await?;
    stop(&shutdown).await
}

/// A dropped peer does not stop a fresh connection from working.
#[tokio::test]
async fn disconnected_peer_leaves_a_fresh_connection_healthy() -> TestResult {
    let cap = fragmentation_config()?.fragment_payload_cap.get();
    let (addr, shutdown) = spawn_echo_server().await?;

    let mut broken = TcpStream::connect(addr).await?;
    // Announce a frame that never arrives, then disconnect.
    let mut partial = write_network_u32(64).to_vec();
    partial.extend_from_slice(&[1, 2, 3]);
    broken.write_all(&partial).await?;
    drop(broken);

    let mut fresh = TcpStream::connect(addr).await?;
    let large = large_payload(cap + 1);
    write_envelope(
        &mut fresh,
        &Envelope::new(ROUTE_ID, Some(FRESH_CORRELATION), large.clone()),
    )
    .await?;

    let frames = [
        read_reply_frame(&mut fresh).await?,
        read_reply_frame(&mut fresh).await?,
    ];
    verify_reply_fragments(ReplyExpectation {
        frames: &frames,
        identity: ReplyIdentity {
            correlation: Some(FRESH_CORRELATION),
            message_id: MessageId::new(0),
        },
        lengths: &[cap, 1],
        payload: &large,
    })?;

    expect_eof(&mut fresh, "the fresh connection").await?;
    stop(&shutdown).await
}
