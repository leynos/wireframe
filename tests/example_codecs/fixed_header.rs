//! Tests for the custom fixed-header example codec.

use std::{io, sync::Arc, time::Duration};

use bytes::{BufMut, Bytes, BytesMut};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::codec::{Decoder, Encoder};
use wireframe::{
    app::{Envelope, Packet, WireframeApp},
    codec::{
        FrameCodec,
        examples::{FixedHeaderFrame, FixedHeaderFrameCodec, MysqlFrame, MysqlFrameCodec},
    },
    correlation::CorrelatableFrame,
    serializer::{BincodeSerializer, Serializer},
    test_helpers::{JoinOutcome, ServerTaskGuard},
};
use wireframe_testing::TestError;

/// Assemble a frame from an explicit header and payload.
fn wire_from_header(header: [u8; 20], payload: &[u8]) -> BytesMut {
    let mut wire = BytesMut::from(header.as_slice());
    wire.extend_from_slice(payload);
    wire
}

/// A literal 20-byte header for the custom fixed-header codec.
#[expect(
    clippy::big_endian_bytes,
    reason = "literal wire vectors must spell the header in network byte order"
)]
fn literal_header(payload_len: usize, frame_len: usize, transaction_id: u32) -> [u8; 20] {
    let payload_len_u32 = u32::try_from(payload_len).expect("test payload length fits in u32");
    let frame_len_u32 = u32::try_from(frame_len).expect("test frame length fits in u32");
    let mut header = Vec::with_capacity(20);
    header.extend_from_slice(&payload_len_u32.to_be_bytes());
    header.extend_from_slice(&frame_len_u32.to_be_bytes());
    header.extend_from_slice(&transaction_id.to_be_bytes());
    header.extend_from_slice(&[0_u8; 8]);
    header.try_into().expect("literal header is 20 bytes")
}

#[test]
fn fixed_header_codec_encoder_writes_literal_header_bytes() {
    let codec = FixedHeaderFrameCodec::new(4096);
    let payload = Bytes::from(vec![0xab_u8; 0x0102]);
    let frame = FixedHeaderFrame {
        transaction_id: 0x0102_0304,
        payload: payload.clone(),
    };

    let mut encoder = codec.encoder();
    let mut wire = BytesMut::new();
    encoder.encode(frame, &mut wire).expect("encode frame");

    let mut expected = vec![
        0x00, 0x00, 0x01, 0x02, // payload length: 258
        0x00, 0x00, 0x01, 0x16, // frame length: 278 = 258 + 20
        0x01, 0x02, 0x03, 0x04, // transaction identifier
    ];
    expected.extend_from_slice(&[0_u8; 8]);
    expected.extend_from_slice(&payload);

    assert_eq!(wire.as_ref(), expected.as_slice());
}

#[test]
fn fixed_header_codec_decoder_ignores_literal_reserved_bytes() {
    let codec = FixedHeaderFrameCodec::new(4096);
    let payload = b"reserved";
    let header = [
        0x00, 0x00, 0x00, 0x08, // payload length
        0x00, 0x00, 0x00, 0x1c, // frame length: 28 = 8 + 20
        0x01, 0x02, 0x03, 0x04, // transaction identifier
        0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff, 0x11, 0x22,
    ];
    let mut wire = wire_from_header(header, payload);

    let frame = codec
        .decoder()
        .decode(&mut wire)
        .expect("decode frame")
        .expect("missing frame");

    assert!(wire.is_empty(), "unexpected trailing bytes");
    assert_eq!(frame.transaction_id, 0x0102_0304);
    assert_eq!(frame.payload.as_ref(), payload.as_slice());
}

#[test]
fn fixed_header_codec_round_trips_zero_length_payload() {
    let codec = FixedHeaderFrameCodec::new(4096);
    let frame = FixedHeaderFrame {
        transaction_id: 9,
        payload: Bytes::new(),
    };

    let mut encoder = codec.encoder();
    let mut wire = BytesMut::new();
    encoder.encode(frame, &mut wire).expect("encode frame");
    assert_eq!(
        wire.as_ref(),
        &[
            0x00, 0x00, 0x00, 0x00, // payload length
            0x00, 0x00, 0x00, 0x14, // frame length: 20
            0x00, 0x00, 0x00, 0x09, // transaction identifier
            0, 0, 0, 0, 0, 0, 0, 0,
        ][..]
    );

    let decoded = codec
        .decoder()
        .decode(&mut wire)
        .expect("decode frame")
        .expect("missing frame");
    assert_eq!(decoded.transaction_id, 9);
    assert!(decoded.payload.is_empty());
}

#[test]
fn fixed_header_codec_enforces_payload_limit_on_encode() {
    let limit = 8;
    let codec = FixedHeaderFrameCodec::new(limit);
    let mut encoder = codec.encoder();

    let mut wire = BytesMut::new();
    encoder
        .encode(
            FixedHeaderFrame {
                transaction_id: 1,
                payload: Bytes::from(vec![0_u8; limit]),
            },
            &mut wire,
        )
        .expect("exact-limit payload should encode");

    let err = encoder
        .encode(
            FixedHeaderFrame {
                transaction_id: 1,
                payload: Bytes::from(vec![0_u8; limit + 1]),
            },
            &mut BytesMut::new(),
        )
        .expect_err("over-limit payload should be rejected");

    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    assert!(err.to_string().contains("payload too large"));
}

#[test]
fn fixed_header_codec_enforces_payload_limit_on_decode() {
    let limit = 8;
    let codec = FixedHeaderFrameCodec::new(limit);

    let exact_header = literal_header(limit, limit + 20, 1);
    let mut wire = wire_from_header(exact_header, &[0x5a_u8; 8]);
    let frame = codec
        .decoder()
        .decode(&mut wire)
        .expect("decode exact-limit frame")
        .expect("missing frame");
    assert_eq!(frame.payload.len(), limit);

    let over_limit_header = literal_header(limit + 1, limit + 21, 1);
    let mut over_limit_wire = BytesMut::from(&over_limit_header[..]);
    let err = codec
        .decoder()
        .decode(&mut over_limit_wire)
        .expect_err("over-limit payload should be rejected");
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert!(err.to_string().contains("payload too large"));
}

#[test]
fn fixed_header_codec_reports_oversized_length_before_size_mismatch() {
    let codec = FixedHeaderFrameCodec::new(8);
    // Both fields are wrong: the payload is over the limit and the frame
    // length does not equal the payload length plus the header. The limit
    // check runs first, so the oversized error must win.
    let header = literal_header(9, 1, 1);
    let mut wire = BytesMut::from(&header[..]);

    let err = codec
        .decoder()
        .decode(&mut wire)
        .expect_err("oversized inconsistent header should be rejected");

    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert!(
        err.to_string().contains("payload too large"),
        "expected the payload-limit error, got: {err}"
    );
}

/// Encode and decode one frame, returning the decoded frame.
fn round_trip<C: FrameCodec>(codec: &C, item: C::Frame) -> C::Frame {
    let mut encoder = codec.encoder();
    let mut wire = BytesMut::new();
    encoder.encode(item, &mut wire).expect("encode frame");

    let mut decoder = codec.decoder();
    let frame = decoder
        .decode(&mut wire)
        .expect("decode frame")
        .expect("missing frame");
    assert!(wire.is_empty(), "unexpected trailing bytes");
    frame
}

#[test]
fn fixed_header_codec_rejects_payload_lengths_the_frame_field_cannot_hold() {
    let codec = FixedHeaderFrameCodec::new(usize::MAX);
    let payload_len = usize::try_from(u32::MAX - 19).expect("test length fits usize");
    let header = literal_header(payload_len, 1, 1);
    let mut wire = BytesMut::from(&header[..]);

    let err = codec
        .decoder()
        .decode(&mut wire)
        .expect_err("unrepresentable payload length should be rejected");

    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert!(err.to_string().contains("payload too large"));
}

#[test]
fn fixed_header_codec_round_trips_payload_and_correlation() {
    let codec = FixedHeaderFrameCodec::new(8);
    let payload = Bytes::from(vec![1_u8, 2, 3, 4, 5, 6, 7, 8]);
    let frame = FixedHeaderFrame {
        transaction_id: 42,
        payload: payload.clone(),
    };

    let decoded = round_trip(&codec, frame);

    assert_eq!(decoded.transaction_id, 42);
    assert_eq!(
        FixedHeaderFrameCodec::frame_payload(&decoded),
        payload.as_ref()
    );
    assert_eq!(FixedHeaderFrameCodec::correlation_id(&decoded), Some(42));
}

#[test]
fn fixed_header_codec_rejects_invalid_total_size() {
    let codec = FixedHeaderFrameCodec::new(16);
    let mut decoder = codec.decoder();
    let mut buf = BytesMut::new();
    buf.put_u32(1);
    buf.put_u32(1);
    buf.put_u32(7);
    buf.extend_from_slice(&[0_u8; 8]);

    let err = decoder
        .decode(&mut buf)
        .expect_err("expected invalid total size error");
    assert_eq!(
        err.kind(),
        io::ErrorKind::InvalidData,
        "err.kind() should equal io::ErrorKind::InvalidData"
    );
}

#[test]
fn mysql_codec_rejects_oversized_payload() {
    let codec = MysqlFrameCodec::new(3);
    let mut encoder = codec.encoder();
    let mut buf = BytesMut::new();

    let err = encoder
        .encode(
            MysqlFrame {
                sequence_id: 0,
                payload: Bytes::from(vec![0_u8; 4]),
            },
            &mut buf,
        )
        .expect_err("expected oversized payload error");
    assert_eq!(
        err.kind(),
        io::ErrorKind::InvalidInput,
        "err.kind() should equal io::ErrorKind::InvalidInput"
    );
}

#[tokio::test]
#[expect(deprecated, reason = "test covers the legacy builder connection API")]
async fn fixed_header_codec_round_trips_through_app() {
    let codec = FixedHeaderFrameCodec::new(64);
    let client_codec = codec.clone();
    let app = WireframeApp::<BincodeSerializer, (), Envelope>::new()
        .expect("build app")
        .with_codec(codec.clone())
        .route(1, Arc::new(|_: &Envelope, _| Box::pin(async {})))
        .expect("route handler");

    let (mut client, server) = tokio::io::duplex(256);
    let server_guard = ServerTaskGuard::new(tokio::spawn(async move {
        app.handle_connection_result(server).await
    }));

    let (output, server_result) = server_guard
        .run_and_join_within(Duration::from_secs(10), async move {
            let request = Envelope::new(1, None, b"ping".to_vec());
            let payload = BincodeSerializer
                .serialize(&request)
                .expect("serialize request");

            let mut encoder = client_codec.encoder();
            let mut buf = BytesMut::new();
            encoder
                .encode(
                    FixedHeaderFrame {
                        transaction_id: 7,
                        payload: Bytes::from(payload),
                    },
                    &mut buf,
                )
                .expect("encode request");

            client.write_all(&buf).await.expect("write request");
            client.shutdown().await.expect("shutdown client");

            let mut output = Vec::new();
            client
                .read_to_end(&mut output)
                .await
                .expect("read response");
            Ok::<Vec<u8>, TestError>(output)
        })
        .await
        .expect("guarded client work must succeed");
    match server_result {
        JoinOutcome::Finished(result) => result.expect("server should exit cleanly"),
        JoinOutcome::Failed(error) => panic!("server task failed: {error}"),
        JoinOutcome::TimedOut => panic!("server did not exit within the bound"),
    }

    let mut decoder = codec.decoder();
    let mut response_buf = BytesMut::from(&output[..]);
    let response_frame = decoder
        .decode(&mut response_buf)
        .expect("decode response")
        .expect("response frame");
    assert!(response_buf.is_empty(), "unexpected trailing bytes");

    let (response_env, _) = BincodeSerializer
        .deserialize::<Envelope>(&response_frame.payload)
        .expect("deserialize response");
    assert_eq!(
        response_env.correlation_id(),
        Some(7),
        "response_env.correlation_id() should equal Some(7)"
    );
    let response_payload = response_env.into_parts().into_payload();
    assert_eq!(
        response_payload,
        b"ping".to_vec(),
        "response_payload should equal b\"ping\".to_vec()"
    );
}
