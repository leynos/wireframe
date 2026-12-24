//! Unit tests for outbound client fragmentation.
//!
//! These pin the wire shape of a fragmented request, independently inspect
//! its fragment payloads, and check the error-hook notification for a message
//! that cannot be decoded into an envelope.

use std::{
    io,
    num::NonZeroUsize,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use bincode::{borrow_decode_from_slice, config};

use super::send_streaming_infra::spawn_receiving_server;
use crate::{
    app::{Envelope, Packet},
    byte_order::{read_network_u16, write_network_u32},
    client::{
        ClientCodecConfig,
        ClientError,
        WireframeClient,
        send_pipeline::classify_write_error,
    },
    correlation::CorrelatableFrame,
    fragment::{FRAGMENT_MAGIC, FragmentHeader, FragmentationConfig, MessageId},
    serializer::{BincodeSerializer, Serializer},
};

/// Result alias for fallible fragmentation tests.
type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// A serializable message with no envelope structure.
#[derive(bincode::Encode, bincode::BorrowDecode)]
struct NotAnEnvelope(u8);

/// Fragment payload cap configured for the request capture.
const REQUEST_CAP: usize = 5;
/// Frame budget whose derived cap is [`REQUEST_CAP`].
const REQUEST_FRAME_BUDGET: usize = 46;
/// Fixed pre-change wire bytes for the first request fragment, including the
/// big-endian length prefix.
const FIRST_REQUEST_FRAGMENT_HEX: &str = "000000120701030e465241470003000000a5a5a5a5a5";
/// Fixed pre-change wire bytes for the second request fragment, including the
/// big-endian length prefix.
const SECOND_REQUEST_FRAGMENT_HEX: &str = "000000120701030e465241470003000100a5a5a5a5a5";
/// Fixed pre-change wire bytes for the third request fragment, including the
/// big-endian length prefix.
const THIRD_REQUEST_FRAGMENT_HEX: &str = "0000000e0701030a465241470003000201a5";

/// Build the fragmentation config pinned to the request capture's payload cap.
fn pinned_request_config() -> TestResult<FragmentationConfig> {
    let config = FragmentationConfig::for_frame_budget(
        REQUEST_FRAME_BUDGET,
        NonZeroUsize::new(4096).ok_or("message limit must be non-zero")?,
        Duration::from_secs(5),
    )
    .ok_or("frame budget must exceed fragment overhead")?;
    if config.fragment_payload_cap.get() != REQUEST_CAP {
        return Err(format!(
            "the pinned capture expects cap {REQUEST_CAP}, got {}",
            config.fragment_payload_cap.get()
        )
        .into());
    }
    Ok(config)
}

/// Decode one received frame into its envelope.
fn decode_envelope(frame: &[u8]) -> TestResult<Envelope> {
    let (envelope, _consumed) = BincodeSerializer.deserialize(frame)?;
    Ok(envelope)
}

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
    let header_end = header_start
        .checked_add(header_len)
        .ok_or("fragment header length overflow")?;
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

/// Inspect one request frame independently and return its fragment bytes.
fn request_fragment_bytes(frame: &[u8], position: usize, total: usize) -> TestResult<Vec<u8>> {
    let envelope = decode_envelope(frame)?;
    if envelope.id() != 7 {
        return Err("every fragment must keep the envelope id".into());
    }
    if envelope.correlation_id() != Some(3) {
        return Err("every fragment must keep the correlation id".into());
    }
    let inspected = inspect_fragment(envelope.payload_bytes())?;
    if inspected.header.message_id() != MessageId::new(0) {
        return Err("every fragment must carry the allocated message id".into());
    }
    let expected_index = u32::try_from(position)?;
    if inspected.header.fragment_index().get() != expected_index {
        return Err(format!(
            "expected fragment {expected_index}, got {}",
            inspected.header.fragment_index().get()
        )
        .into());
    }
    let is_last = position + 1 == total;
    if inspected.header.is_last_fragment() != is_last {
        return Err("only the final fragment must carry the last marker".into());
    }
    Ok(inspected.suffix.to_vec())
}

/// Check the pinned request frames and independently inspect each fragment.
fn verify_request_frames(frames: &[Vec<u8>], payload: &[u8]) -> TestResult {
    let pinned = [
        (FIRST_REQUEST_FRAGMENT_HEX, "first request fragment"),
        (SECOND_REQUEST_FRAGMENT_HEX, "second request fragment"),
        (THIRD_REQUEST_FRAGMENT_HEX, "third request fragment"),
    ];
    if frames.len() != pinned.len() {
        return Err(format!(
            "expected {} fragments, got {} frames",
            pinned.len(),
            frames.len()
        )
        .into());
    }
    for (frame, (expected_hex, label)) in frames.iter().zip(pinned.iter()) {
        check_pinned_frame(frame, expected_hex, label)?;
    }
    let mut reassembled = Vec::new();
    for (position, frame) in frames.iter().enumerate() {
        reassembled.extend_from_slice(&request_fragment_bytes(frame, position, frames.len())?);
    }
    if reassembled != payload {
        return Err("reassembled fragments must reproduce the request payload".into());
    }
    Ok(())
}

#[tokio::test]
async fn fragmented_request_emits_transport_fragments() -> TestResult {
    let server = spawn_receiving_server().await?;
    let payload = vec![0xa5_u8; REQUEST_CAP.saturating_mul(2).saturating_add(1)];
    let sent_payload = payload.clone();
    let frames = server
        .run_guarded(|addr| async move {
            let config = pinned_request_config()?;
            let mut client = WireframeClient::builder()
                .fragmentation(Some(config))
                .connect(addr)
                .await?;
            client
                .send(&Envelope::new(7, Some(3), sent_payload))
                .await?;

            // Drop the client so the server observes EOF and can be joined.
            drop(client);
            Ok(())
        })
        .await?
        .1;
    verify_request_frames(&frames, &payload)
}

#[tokio::test]
async fn request_at_fragment_cap_stays_unfragmented() -> TestResult {
    let server = spawn_receiving_server().await?;
    let payload = vec![0xa5_u8; REQUEST_CAP];
    let request = Envelope::new(7, Some(3), payload.clone());
    let expected = BincodeSerializer.serialize(&request)?;
    let frames = server
        .run_guarded(|addr| async move {
            let config = pinned_request_config()?;
            let mut client = WireframeClient::builder()
                .fragmentation(Some(config))
                .connect(addr)
                .await?;
            client.send(&Envelope::new(7, Some(3), payload)).await?;
            // Drop the client so the server observes EOF and can be joined.
            drop(client);
            Ok(())
        })
        .await?
        .1;
    if frames.len() != 1 {
        return Err(format!("expected one frame, got {}", frames.len()).into());
    }
    let frame = frames.first().ok_or("expected one unfragmented frame")?;
    if frame.as_slice() != expected.as_slice() {
        return Err(format!(
            "singleton request must keep original bytes\n  actual: {}\n  expected: {}",
            encode_hex(frame),
            encode_hex(&expected)
        )
        .into());
    }
    Ok(())
}

#[test]
fn a_write_failure_after_one_frame_is_a_partial_write() {
    let transport = |kind| ClientError::from(io::Error::new(kind, "transport"));

    let first_frame = classify_write_error(transport(io::ErrorKind::BrokenPipe), 0);
    assert!(
        matches!(first_frame, ClientError::Wireframe(_)),
        "a first-frame transport error must keep its classification"
    );

    let partial = classify_write_error(transport(io::ErrorKind::BrokenPipe), 1);
    match partial {
        ClientError::PartialWrite { frames_sent, .. } => {
            assert_eq!(
                frames_sent, 1,
                "the partial write must report its frame count"
            );
        }
        other => panic!("expected PartialWrite, got {other:?}"),
    }
}

#[tokio::test]
async fn a_smaller_codec_rejects_a_config_sized_for_the_old_one() -> TestResult {
    let config = FragmentationConfig::for_frame_budget(
        1024,
        NonZeroUsize::new(4096).ok_or("non-zero message size")?,
        Duration::from_secs(5),
    )
    .ok_or("the frame budget has room for fragments")?;

    let result = WireframeClient::builder()
        .fragmentation(Some(config))
        .with_codec(ClientCodecConfig::default().max_frame_length(128))
        .connect("127.0.0.1:9".parse()?)
        .await;

    match result {
        Err(ClientError::IncompatibleFragmentation { .. }) => Ok(()),
        other => Err(format!("expected IncompatibleFragmentation, got {other:?}").into()),
    }
}

#[tokio::test]
async fn preparation_failure_notifies_the_error_hook() -> TestResult {
    let server = spawn_receiving_server().await?;

    let ((error, notifications), frames) = server
        .run_guarded(send_non_envelope_under_fragmentation)
        .await?;
    if !matches!(error, ClientError::FragmentPrepare(_)) {
        return Err(format!("expected FragmentPrepare, got {error:?}").into());
    }
    let observed_notifications = notifications.load(Ordering::SeqCst);
    if observed_notifications != 1 {
        return Err(format!(
            "the error hook must observe exactly one preparation failure, observed \
             {observed_notifications}"
        )
        .into());
    }
    if !frames.is_empty() {
        return Err(format!(
            "a preparation failure must send no frames, sent {}",
            frames.len()
        )
        .into());
    }
    Ok(())
}

/// Connect a fragmenting client with an error hook, send a non-envelope, and
/// report the send error plus the hook notifications.
///
/// Kept as a named function so the guarded body stays shallow: nesting the
/// builder and the callback inside `run_guarded`'s closure trips Clippy's
/// `excessive_nesting`.
async fn send_non_envelope_under_fragmentation(
    addr: std::net::SocketAddr,
) -> crate::testkit::TestResult<(ClientError, Arc<AtomicUsize>)> {
    let notifications = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&notifications);
    let mut client = WireframeClient::builder()
        .enable_fragmentation()
        .on_error(move |_error| {
            let callback_counter = counter.clone();
            async move {
                callback_counter.fetch_add(1, Ordering::SeqCst);
            }
        })
        .connect(addr)
        .await?;

    let error = client
        .send(&NotAnEnvelope(1))
        .await
        .expect_err("a non-envelope message cannot be fragmented");
    // Drop the client so the server observes EOF and can be joined.
    drop(client);
    Ok((error, notifications))
}
