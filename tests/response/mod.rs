//! Tests covering response serialization and framing logic.
//!
//! These verify normal encoding as well as error conditions like
//! write failures and encode errors.
#![cfg(not(loom))]
#![forbid(unsafe_code)]
#![recursion_limit = "256"]

// The connection pipeline's future nests deeply enough that the pinned nightly
// used for the dylint gate overflows the default query-depth limit while
// computing the layout of the async test bodies. The compiler recommends a
// higher limit for this crate.

use std::sync::Arc;

use bytes::BytesMut;
use pretty_assertions::assert_eq;
use rstest::rstest;
use tokio::io::AsyncReadExt;
use tokio_util::codec::{Decoder, Encoder, Framed, LengthDelimitedCodec};
use wireframe::{
    app::{Envelope, Packet, WireframeApp},
    frame::{Endianness, LengthFormat},
    message::Message,
    serializer::{BincodeSerializer, Serializer},
};
use wireframe_testing::{
    TestApp,
    TestResult,
    decode_frames,
    decode_frames_with_max,
    encode_frame,
    run_app,
};

#[path = "response_errors.rs"]
mod response_errors;

// Larger cap used for oversized frame tests.
const LARGE_FRAME: usize = 16 * 1024 * 1024;

#[derive(bincode::Encode, bincode::BorrowDecode, PartialEq, Debug)]
struct TestResp(u32);

#[derive(bincode::Encode, bincode::BorrowDecode, PartialEq, Debug)]
struct Large(Vec<u8>);

fn single_response_frame<'a, T>(
    frames: &'a [T],
    count_description: &str,
    missing_message: &'static str,
) -> TestResult<&'a T> {
    if frames.len() != 1 {
        return Err(format!("expected {count_description}, got {}", frames.len()).into());
    }
    Ok(frames.first().ok_or(missing_message)?)
}

fn check_payload_length(actual: usize, expected: usize, description: &str) -> TestResult {
    if actual != expected {
        return Err(format!("{description} mismatch: expected {expected}, got {actual}").into());
    }
    Ok(())
}

/// Tests that sending a response serializes and frames the data correctly,
/// and that the response can be decoded and deserialized back to its original value asynchronously.
#[tokio::test]
async fn send_response_encodes_and_frames() -> TestResult {
    let app = TestApp::new().expect("failed to create app");

    let mut out = Vec::new();
    app.send_response(&mut out, &TestResp(7))
        .await
        .map_err(|e| format!("send_response failed: {e}"))?;

    let frames = decode_frames(&out)?;
    let frame =
        single_response_frame(&frames, "a single response frame", "expected frame missing")?;
    let (decoded, _) =
        TestResp::from_bytes(frame).map_err(|e| format!("deserialize failed: {e}"))?;
    if decoded != TestResp(7) {
        return Err(format!(
            "decoded payload mismatch: expected {:?}, got {:?}",
            TestResp(7),
            decoded
        )
        .into());
    }
    Ok(())
}

/// Tests that decoding with an incomplete length prefix header returns `None` and does not consume
/// any bytes from the buffer.
///
/// This ensures that the decoder waits for the full header before attempting to decode a frame.
#[tokio::test]
async fn length_prefixed_decode_requires_complete_header() {
    let app = TestApp::new().expect("failed to create app");
    let mut codec = app.length_codec();
    let mut buf = BytesMut::from(&[0x00, 0x00, 0x00][..]); // only 3 bytes
    assert!(
        codec.decode(&mut buf).expect("decode failed").is_none(),
        "assertion failed: codec.decode(&mut buf).expect(\"decode failed\").is_none()"
    );
    assert_eq!(buf.len(), 3, "buf.len() should equal 3"); // nothing consumed
}

/// Tests that decoding with a complete length prefix but incomplete frame data returns `None`
/// and consumes only the 4-byte length prefix.
///
/// Confirms that the decoder leaves the incomplete body in the buffer until the full frame arrives.
#[tokio::test]
async fn length_prefixed_decode_requires_full_frame() {
    let app = TestApp::new().expect("failed to create app");
    let mut codec = app.length_codec();
    let mut buf = BytesMut::from(&[0x00, 0x00, 0x00, 0x05, 0x01, 0x02][..]);
    assert!(
        codec.decode(&mut buf).expect("decode failed").is_none(),
        "assertion failed: codec.decode(&mut buf).expect(\"decode failed\").is_none()"
    );
    // LengthDelimitedCodec consumes the length prefix even if the frame
    // remains incomplete.
    assert_eq!(buf.len(), 2, "buf.len() should equal 2");
}

/// A custom length prefix round-trips the supplied frame.
#[rstest]
#[case(LengthFormat::u16_be(), vec![1, 2, 3, 4], vec![0x00, 0x04])]
#[case(LengthFormat::u32_le(), vec![9, 8, 7], vec![3, 0, 0, 0])]
fn custom_length_roundtrip(
    #[case] fmt: LengthFormat,
    #[case] frame: Vec<u8>,
    #[case] prefix: Vec<u8>,
) {
    let mut builder = LengthDelimitedCodec::builder();
    builder.length_field_length(fmt.bytes());
    if fmt.endianness() == Endianness::Little {
        builder.little_endian();
    }
    let mut codec = builder.new_codec();
    let mut buf = BytesMut::with_capacity(frame.len() + prefix.len());
    codec
        .encode(bytes::Bytes::from(frame.clone()), &mut buf)
        .expect("encode failed");
    let head = buf
        .get(..prefix.len())
        .expect("encoded buffer shorter than prefix");
    assert_eq!(head, &prefix[..], "head should equal &prefix[..]");
    let decoded = codec
        .decode(&mut buf)
        .expect("decode failed")
        .expect("frame missing");
    assert_eq!(decoded, frame, "decoded should equal frame");
    assert!(buf.is_empty(), "unexpected trailing bytes after decode");
}

#[rstest]
#[case(0, Endianness::Big)]
#[case(9, Endianness::Little)]
fn encode_fails_for_invalid_prefix_size(#[case] bytes: usize, #[case] endian: Endianness) {
    let err = LengthFormat::try_new(bytes, endian).expect_err("invalid width should error");
    assert_eq!(
        err.kind(),
        std::io::ErrorKind::InvalidInput,
        "err.kind() should equal std::io::ErrorKind::InvalidInput"
    );
}

#[rstest]
#[case(0, Endianness::Little)]
#[case(9, Endianness::Big)]
fn decode_fails_for_invalid_prefix_size(#[case] bytes: usize, #[case] endian: Endianness) {
    let err = LengthFormat::try_new(bytes, endian).expect_err("invalid width should error");
    assert_eq!(
        err.kind(),
        std::io::ErrorKind::InvalidInput,
        "err.kind() should equal std::io::ErrorKind::InvalidInput"
    );
}

#[rstest]
#[case(LengthFormat::new(1, Endianness::Big), 256)]
#[case(LengthFormat::new(2, Endianness::Little), 65_536)]
fn encode_fails_for_length_too_large(#[case] fmt: LengthFormat, #[case] len: usize) {
    let frame = vec![0u8; len];
    let mut buf = BytesMut::new();
    let err = fmt
        .write_len(frame.len(), &mut buf)
        .expect_err("expected error");
    assert_eq!(
        err.kind(),
        std::io::ErrorKind::InvalidInput,
        "err.kind() should equal std::io::ErrorKind::InvalidInput"
    );
}

#[tokio::test]
async fn send_response_framed_with_codec_writes_encoded_frame() {
    let app = TestApp::new().expect("failed to create app");
    let (client, mut server) = tokio::io::duplex(1024);
    let mut framed = Framed::new(client, app.length_codec());

    app.send_response_framed_with_codec(&mut framed, &TestResp(11))
        .await
        .expect("framed send should succeed");
    drop(framed);

    let mut out = Vec::new();
    server
        .read_to_end(&mut out)
        .await
        .expect("read framed bytes");
    let decoded_frames = decode_frames(&out).expect("decode response frames");
    assert_eq!(
        decoded_frames.len(),
        1,
        "decoded_frames.len() should equal 1"
    );
    let frame = decoded_frames.first().expect("response frame missing");
    let (decoded, _) = TestResp::from_bytes(frame).expect("deserialize response");
    assert_eq!(decoded, TestResp(11), "decoded should equal TestResp(11)");
}

#[tokio::test]
async fn send_response_framed_sends_raw_serialized_payload() -> TestResult {
    let app = WireframeApp::<BincodeSerializer, (), Envelope>::new().expect("failed to create app");
    let (client, mut server) = tokio::io::duplex(1024);
    let mut framed = Framed::new(client, app.length_codec());
    let message = TestResp(23);
    let expected = BincodeSerializer
        .serialize(&message)
        .map_err(|e| format!("serialize failed: {e}"))?;

    app.send_response_framed(&mut framed, &message)
        .await
        .map_err(|e| format!("framed send failed: {e}"))?;
    drop(framed);

    let mut out = Vec::new();
    server
        .read_to_end(&mut out)
        .await
        .map_err(|e| format!("read framed output failed: {e}"))?;
    let decoded_frames = decode_frames(&out)?;
    let frame = single_response_frame(
        &decoded_frames,
        "one response frame",
        "response frame missing",
    )?;
    if frame != &expected {
        return Err(format!(
            "serialized response frame mismatch: expected {expected:?}, got {frame:?}"
        )
        .into());
    }
    Ok(())
}

#[tokio::test]
async fn send_response_framed_honours_buffer_capacity() -> TestResult {
    let app = TestApp::new()?.buffer_capacity(LARGE_FRAME);
    let (client, mut server) = tokio::io::duplex(10 * 1024 * 1024);
    let mut framed = Framed::new(client, app.length_codec());
    let payload = vec![0_u8; 9 * 1024 * 1024];

    app.send_response_framed(&mut framed, &Large(payload.clone()))
        .await
        .map_err(|e| format!("framed send failed: {e}"))?;
    drop(framed);

    let mut out = Vec::new();
    server
        .read_to_end(&mut out)
        .await
        .map_err(|e| format!("read framed output failed: {e}"))?;
    let decoded_frames = decode_frames_with_max(&out, LARGE_FRAME)?;
    let frame = single_response_frame(
        &decoded_frames,
        "one response frame",
        "response frame missing",
    )?;
    let (decoded, _) = Large::from_bytes(frame).map_err(|e| format!("deserialize failed: {e}"))?;
    check_payload_length(decoded.0.len(), payload.len(), "decoded payload length")?;
    Ok(())
}

/// Ensures `send_response` permits frames up to the configured buffer capacity,
/// exceeding the codec's default 8 MiB limit.
#[tokio::test]
async fn send_response_honours_buffer_capacity() -> TestResult {
    let app = TestApp::new()?.buffer_capacity(LARGE_FRAME);

    let payload = vec![0_u8; 9 * 1024 * 1024];
    let large = Large(payload.clone());
    let mut out = Vec::new();

    app.send_response(&mut out, &large)
        .await
        .map_err(|e| format!("send_response failed: {e}"))?;

    let frames = decode_frames_with_max(&out, LARGE_FRAME)?;
    let frame =
        single_response_frame(&frames, "a single response frame", "response frame missing")?;
    let (decoded, _) = Large::from_bytes(frame).map_err(|e| format!("deserialize failed: {e}"))?;
    check_payload_length(decoded.0.len(), payload.len(), "decoded payload length")?;
    Ok(())
}

/// Verifies inbound and outbound codecs respect the application's buffer
/// capacity by round-tripping a 9 MiB payload.
#[tokio::test]
async fn process_stream_honours_buffer_capacity() -> TestResult {
    let app = TestApp::new()?
        .buffer_capacity(LARGE_FRAME)
        .route(1, Arc::new(|_: &Envelope, _| Box::pin(async {})))?;

    let payload = vec![0_u8; 9 * 1024 * 1024];
    let env = Envelope::new(1, None, payload.clone());
    let bytes = BincodeSerializer
        .serialize(&env)
        .map_err(|e| format!("serialize failed: {e}"))?;

    let mut codec = app.length_codec();
    let frame = encode_frame(&mut codec, bytes)?;
    let out = run_app(app, vec![frame], Some(10 * 1024 * 1024)).await?;

    let frames = decode_frames_with_max(&out, LARGE_FRAME)?;
    let response_frame =
        single_response_frame(&frames, "a single response frame", "response frame missing")?;
    let (resp_env, _) = BincodeSerializer
        .deserialize::<Envelope>(response_frame)
        .map_err(|e| format!("deserialize failed: {e}"))?;
    let resp_len = resp_env.into_parts().into_payload().len();
    check_payload_length(resp_len, payload.len(), "response payload length")?;
    Ok(())
}
