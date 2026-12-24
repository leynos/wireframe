//! Integration tests for the shared client and server frame-length policy.
//!
//! The client configuration, the server codec constructor, and the application
//! builder must clamp a requested maximum to one inclusive range. The table
//! below pins explicit contract values rather than computing them from the
//! production clamp, and the behavioural cases exercise the real encoders and
//! decoders at the range boundaries.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

use std::io;

use bytes::{Bytes, BytesMut};
use rstest::rstest;
use tokio_util::codec::{Decoder, Encoder, LengthDelimitedCodecError};
use wireframe::{
    app::WireframeApp,
    byte_order::write_network_u32,
    client::ClientCodecConfig,
    codec::{
        CodecError,
        FrameCodec,
        FramingError,
        LENGTH_HEADER_SIZE,
        LengthDelimitedFrameCodec,
        MAX_FRAME_LENGTH,
        MIN_FRAME_LENGTH,
    },
    frame::Endianness,
};

/// Smallest maximum frame length allowed by the public contract.
const CONTRACT_MINIMUM: usize = 64;
/// Largest maximum frame length allowed by the public contract (16 MiB).
const CONTRACT_MAXIMUM: usize = 16_777_216;
/// Documented default maximum frame length for both built-in codecs.
const CONTRACT_DEFAULT: usize = 1024;

/// Decoder entry point used to check oversized length prefixes.
#[derive(Clone, Copy, Debug)]
enum EntryPoint {
    /// The ordinary `Decoder::decode` read path.
    Decode,
    /// The end-of-stream `Decoder::decode_eof` path.
    DecodeEof,
}

/// Encode `payload` as one frame with a fresh encoder for `codec`.
fn encode_payload<F: FrameCodec>(codec: &F, payload: &[u8]) -> io::Result<BytesMut> {
    let frame = codec.wrap_payload(Bytes::copy_from_slice(payload));
    let mut encoder = codec.encoder();
    let mut wire = BytesMut::new();
    encoder.encode(frame, &mut wire)?;
    Ok(wire)
}

/// Decode one complete frame from `wire` with a fresh decoder for `codec`.
fn decode_frame<F: FrameCodec>(codec: &F, wire: &[u8]) -> io::Result<Vec<u8>> {
    let mut decoder = codec.decoder();
    let mut buffer = BytesMut::from(wire);
    let frame = decoder
        .decode(&mut buffer)?
        .ok_or_else(|| io::Error::other("expected one complete frame"))?;
    Ok(F::frame_payload(&frame).to_vec())
}

/// Feed only a length prefix to a fresh decoder for `codec` via `entry`.
fn decode_prefix<F: FrameCodec>(
    codec: &F,
    declared: u32,
    entry: EntryPoint,
) -> io::Result<Option<Vec<u8>>> {
    let mut decoder = codec.decoder();
    let prefix = write_network_u32(declared);
    let mut buffer = BytesMut::from(prefix.as_slice());
    let result = match entry {
        EntryPoint::Decode => decoder.decode(&mut buffer)?,
        EntryPoint::DecodeEof => decoder.decode_eof(&mut buffer)?,
    };
    Ok(result.map(|frame| F::frame_payload(&frame).to_vec()))
}

/// Assert `error` keeps Tokio's length-delimited error path and `kind`.
fn assert_client_tokio_error(error: &io::Error, kind: io::ErrorKind) {
    assert_eq!(
        error.kind(),
        kind,
        "client error kind should match the Tokio path"
    );
    let Some(source) = error.get_ref() else {
        panic!("client error should carry a source");
    };
    assert!(
        source.downcast_ref::<LengthDelimitedCodecError>().is_some(),
        "client should preserve Tokio's LengthDelimitedCodecError path"
    );
}

/// Assert `error` is the server's structured oversized-frame error.
fn assert_server_oversized(error: &io::Error, size: usize, max: usize) {
    assert_eq!(
        error.kind(),
        io::ErrorKind::InvalidData,
        "server oversized error should be invalid data"
    );
    let Some(source) = error.get_ref() else {
        panic!("server error should carry a source");
    };
    let Some(codec_error) = source.downcast_ref::<CodecError>() else {
        panic!("server error should wrap a CodecError");
    };
    assert!(
        matches!(
            codec_error,
            CodecError::Framing(FramingError::OversizedFrame {
                size: actual_size,
                max: actual_max,
            }) if *actual_size == size && *actual_max == max
        ),
        "expected OversizedFrame {{ size: {size}, max: {max} }}, got {codec_error:?}"
    );
}

/// Public bounds, defaults, and default wire framing match the contract.
#[test]
fn public_bounds_defaults_and_wire_format_remain_consistent() {
    assert_eq!(
        MIN_FRAME_LENGTH, CONTRACT_MINIMUM,
        "MIN_FRAME_LENGTH should equal the contract minimum"
    );
    assert_eq!(
        MAX_FRAME_LENGTH, CONTRACT_MAXIMUM,
        "MAX_FRAME_LENGTH should equal the contract maximum"
    );
    assert_eq!(
        LENGTH_HEADER_SIZE, 4,
        "LENGTH_HEADER_SIZE should remain four bytes"
    );

    let client = ClientCodecConfig::default();
    assert_eq!(
        client.max_frame_length_value(),
        CONTRACT_DEFAULT,
        "default client limit should equal 1024"
    );
    assert_eq!(
        FrameCodec::max_frame_length(&client),
        CONTRACT_DEFAULT,
        "default client trait limit should equal 1024"
    );
    assert_eq!(
        client.length_format_value().bytes(),
        4,
        "default client length prefix should be four bytes"
    );
    assert_eq!(
        client.length_format_value().endianness(),
        Endianness::Big,
        "default client length prefix should be big-endian"
    );

    let server = LengthDelimitedFrameCodec::default();
    assert_eq!(
        server.max_frame_length(),
        CONTRACT_DEFAULT,
        "default server codec limit should equal 1024"
    );
    let app: WireframeApp = WireframeApp::new().expect("application builder should initialize");
    assert_eq!(
        app.codec().max_frame_length(),
        CONTRACT_DEFAULT,
        "default application codec limit should equal 1024"
    );

    let expected_wire = [0_u8, 0, 0, 2, b'o', b'k'];
    let client_wire = encode_payload(&client, b"ok").expect("default client frame should encode");
    assert_eq!(
        client_wire.as_ref(),
        expected_wire.as_slice(),
        "default client framing should be four-byte big-endian"
    );
    let server_wire = encode_payload(&server, b"ok").expect("default server frame should encode");
    assert_eq!(
        server_wire.as_ref(),
        expected_wire.as_slice(),
        "default server framing should be four-byte big-endian"
    );
    let app_wire =
        encode_payload(app.codec(), b"ok").expect("default application frame should encode");
    assert_eq!(
        app_wire.as_ref(),
        expected_wire.as_slice(),
        "default application framing should be four-byte big-endian"
    );
}

/// One explicit table exercises client, server, and builder configuration.
#[rstest]
#[case::zero(0, 64)]
#[case::just_below_minimum(63, 64)]
#[case::at_minimum(64, 64)]
#[case::just_above_minimum(65, 65)]
#[case::just_below_maximum(CONTRACT_MAXIMUM - 1, CONTRACT_MAXIMUM - 1)]
#[case::at_maximum(CONTRACT_MAXIMUM, CONTRACT_MAXIMUM)]
#[case::just_above_maximum(CONTRACT_MAXIMUM + 1, CONTRACT_MAXIMUM)]
#[case::usize_maximum(usize::MAX, CONTRACT_MAXIMUM)]
fn public_configurations_clamp_to_identical_limits(
    #[case] requested: usize,
    #[case] expected: usize,
) {
    let client = ClientCodecConfig::default().max_frame_length(requested);
    let server = LengthDelimitedFrameCodec::new(requested);
    let app: WireframeApp = WireframeApp::new()
        .expect("application builder should initialize")
        .buffer_capacity(requested);

    assert_eq!(
        client.max_frame_length_value(),
        expected,
        "client configured limit for {requested} bytes"
    );
    assert_eq!(
        FrameCodec::max_frame_length(&client),
        expected,
        "client trait limit for {requested} bytes"
    );
    assert_eq!(
        server.max_frame_length(),
        expected,
        "server configured limit for {requested} bytes"
    );
    assert_eq!(
        FrameCodec::max_frame_length(&server),
        expected,
        "server trait limit for {requested} bytes"
    );
    assert_eq!(
        app.codec().max_frame_length(),
        expected,
        "application builder limit for {requested} bytes"
    );
    assert_eq!(
        client.max_frame_length_value(),
        server.max_frame_length(),
        "client and server effective limits should agree for {requested} bytes"
    );
}

/// A request below the minimum clamps both codecs to 64 bytes.
#[test]
fn minimum_request_round_trips_64_bytes_and_rejects_65() {
    let client = ClientCodecConfig::default().max_frame_length(0);
    let server = LengthDelimitedFrameCodec::new(0);
    assert_eq!(
        client.max_frame_length_value(),
        CONTRACT_MINIMUM,
        "client should clamp to the minimum"
    );
    assert_eq!(
        server.max_frame_length(),
        CONTRACT_MINIMUM,
        "server should clamp to the minimum"
    );

    let at_limit = vec![0xa5_u8; CONTRACT_MINIMUM];
    let client_wire = encode_payload(&client, &at_limit).expect("client should encode 64 bytes");
    let client_decoded =
        decode_frame(&client, &client_wire).expect("client should decode 64 bytes");
    assert_eq!(
        client_decoded, at_limit,
        "client should round-trip exactly 64 bytes"
    );
    let server_wire = encode_payload(&server, &at_limit).expect("server should encode 64 bytes");
    let server_decoded =
        decode_frame(&server, &server_wire).expect("server should decode 64 bytes");
    assert_eq!(
        server_decoded, at_limit,
        "server should round-trip exactly 64 bytes"
    );

    let over_limit = vec![0_u8; CONTRACT_MINIMUM + 1];
    let client_error =
        encode_payload(&client, &over_limit).expect_err("client should reject a 65-byte payload");
    assert_client_tokio_error(&client_error, io::ErrorKind::InvalidInput);
    let server_error =
        encode_payload(&server, &over_limit).expect_err("server should reject a 65-byte payload");
    assert_server_oversized(&server_error, CONTRACT_MINIMUM + 1, CONTRACT_MINIMUM);
}

/// A prefix declaring 65 bytes is rejected by fresh decoders on both paths.
#[rstest]
#[case::decode(EntryPoint::Decode)]
#[case::decode_eof(EntryPoint::DecodeEof)]
fn decoders_reject_a_prefix_declaring_65_bytes_at_the_minimum(#[case] entry: EntryPoint) {
    let client = ClientCodecConfig::default().max_frame_length(0);
    let server = LengthDelimitedFrameCodec::new(0);
    let declared = u32::try_from(CONTRACT_MINIMUM + 1).expect("65 fits in u32");

    let client_error = decode_prefix(&client, declared, entry)
        .expect_err("client should reject a prefix declaring 65 bytes");
    assert_client_tokio_error(&client_error, io::ErrorKind::InvalidData);
    let server_error = decode_prefix(&server, declared, entry)
        .expect_err("server should reject a prefix declaring 65 bytes");
    assert_server_oversized(&server_error, CONTRACT_MINIMUM + 1, CONTRACT_MINIMUM);
}

/// The ceiling is enforced from a header alone, without a payload allocation.
#[rstest]
#[case::decode(EntryPoint::Decode)]
#[case::decode_eof(EntryPoint::DecodeEof)]
fn decoders_reject_an_oversized_header_at_the_ceiling(#[case] entry: EntryPoint) {
    let client = ClientCodecConfig::default().max_frame_length(usize::MAX);
    let server = LengthDelimitedFrameCodec::new(usize::MAX);
    assert_eq!(
        client.max_frame_length_value(),
        CONTRACT_MAXIMUM,
        "client should clamp to the maximum"
    );
    assert_eq!(
        server.max_frame_length(),
        CONTRACT_MAXIMUM,
        "server should clamp to the maximum"
    );
    let declared = u32::try_from(CONTRACT_MAXIMUM + 1).expect("ceiling plus one fits in u32");

    let client_error = decode_prefix(&client, declared, entry)
        .expect_err("client should reject a prefix above the ceiling");
    assert_client_tokio_error(&client_error, io::ErrorKind::InvalidData);
    let server_error = decode_prefix(&server, declared, entry)
        .expect_err("server should reject a prefix above the ceiling");
    assert_server_oversized(&server_error, CONTRACT_MAXIMUM + 1, CONTRACT_MAXIMUM);
}
