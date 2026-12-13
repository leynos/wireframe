//! Property tests for the custom fixed-header and `MySQL` example codecs.
//!
//! The literal wire-vector tests pin the byte layout for named inputs. These
//! companions check the same codecs over generated payloads: a round trip
//! preserves the frame metadata and consumes the buffer, limits reject
//! oversized payloads on both sides, inconsistent frame lengths never decode,
//! and the sequential fixture's wrapping identifiers match an independent
//! reference model.

use std::io;

use bytes::{Bytes, BytesMut};
use proptest::prelude::*;
use tokio_util::codec::{Decoder, Encoder};
use wireframe::codec::{
    FrameCodec,
    examples::{FixedHeaderFrame, FixedHeaderFrameCodec, MysqlFrame, MysqlFrameCodec},
};
use wireframe_testing::sequential_fixed_header_wire;

/// Both codecs are constructed with this payload limit.
const MAX_PAYLOAD_LEN: usize = 1024;

/// Bytes in a custom fixed-header frame header.
const FIXED_HEADER_LEN: u32 = 20;

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 32,
        .. ProptestConfig::default()
    })]

    /// Encoding then decoding preserves the transaction ID and payload.
    #[test]
    fn fixed_header_round_trips_any_payload_and_transaction_id(
        payload in prop::collection::vec(any::<u8>(), 0..=MAX_PAYLOAD_LEN),
        transaction_id in any::<u32>(),
    ) {
        let codec = FixedHeaderFrameCodec::new(MAX_PAYLOAD_LEN);
        let mut encoder = codec.encoder();
        let mut decoder = codec.decoder();
        let mut wire = BytesMut::new();
        encoder
            .encode(
                FixedHeaderFrame {
                    transaction_id,
                    payload: Bytes::copy_from_slice(&payload),
                },
                &mut wire,
            )
            .expect("a payload within the limit encodes");
        let decoded = decoder
            .decode(&mut wire)
            .expect("valid wire decodes")
            .expect("one frame is present");
        prop_assert!(wire.is_empty(), "the decoder consumes the whole frame");
        prop_assert_eq!(decoded.transaction_id, transaction_id);
        prop_assert_eq!(&decoded.payload[..], &payload[..]);
    }

    /// Encoding then decoding preserves the sequence ID and payload.
    #[test]
    fn mysql_round_trips_any_payload_and_sequence_id(
        payload in prop::collection::vec(any::<u8>(), 0..=MAX_PAYLOAD_LEN),
        sequence_id in any::<u8>(),
    ) {
        let codec = MysqlFrameCodec::new(MAX_PAYLOAD_LEN);
        let mut encoder = codec.encoder();
        let mut decoder = codec.decoder();
        let mut wire = BytesMut::new();
        encoder
            .encode(
                MysqlFrame {
                    sequence_id,
                    payload: Bytes::copy_from_slice(&payload),
                },
                &mut wire,
            )
            .expect("a payload within the limit encodes");
        let decoded = decoder
            .decode(&mut wire)
            .expect("valid wire decodes")
            .expect("one frame is present");
        prop_assert!(wire.is_empty(), "the decoder consumes the whole frame");
        prop_assert_eq!(decoded.sequence_id, sequence_id);
        prop_assert_eq!(&decoded.payload[..], &payload[..]);
    }

    /// Encoding or decoding any payload above the limit is rejected.
    ///
    /// The encoders classify the rejected frame as `InvalidInput`, the
    /// decoders classify the malformed wire as `InvalidData`.
    #[test]
    fn oversized_payloads_are_rejected_on_both_sides(excess in 1_usize..=16) {
        let oversized = vec![0xab_u8; MAX_PAYLOAD_LEN + excess];

        let fixed = FixedHeaderFrameCodec::new(MAX_PAYLOAD_LEN);
        let mut fixed_encoder = fixed.encoder();
        let mut fixed_errors = BytesMut::new();
        let fixed_encode_error = fixed_encoder
            .encode(
                FixedHeaderFrame {
                    transaction_id: 0,
                    payload: Bytes::copy_from_slice(&oversized),
                },
                &mut fixed_errors,
            )
            .expect_err("the encoder rejects an oversized payload");
        prop_assert_eq!(fixed_encode_error.kind(), io::ErrorKind::InvalidInput);
        prop_assert!(fixed_errors.is_empty(), "a rejected frame writes no bytes");

        let mut fixed_decoder = fixed.decoder();
        let mut wire =
            BytesMut::from(declared_fixed_header_wire(MAX_PAYLOAD_LEN + excess).as_slice());
        let fixed_decode_error = fixed_decoder
            .decode(&mut wire)
            .expect_err("the decoder rejects an oversized payload");
        prop_assert_eq!(fixed_decode_error.kind(), io::ErrorKind::InvalidData);

        let mysql = MysqlFrameCodec::new(MAX_PAYLOAD_LEN);
        let mut mysql_encoder = mysql.encoder();
        let mut mysql_errors = BytesMut::new();
        let mysql_encode_error = mysql_encoder
            .encode(
                MysqlFrame {
                    sequence_id: 0,
                    payload: Bytes::copy_from_slice(&oversized),
                },
                &mut mysql_errors,
            )
            .expect_err("the encoder rejects an oversized payload");
        prop_assert_eq!(mysql_encode_error.kind(), io::ErrorKind::InvalidInput);
        prop_assert!(mysql_errors.is_empty(), "a rejected frame writes no bytes");

        let mut mysql_decoder = mysql.decoder();
        let mut header = BytesMut::from(oversized_mysql_header(excess).as_slice());
        let mysql_decode_error = mysql_decoder
            .decode(&mut header)
            .expect_err("the decoder rejects an oversized payload");
        prop_assert_eq!(mysql_decode_error.kind(), io::ErrorKind::InvalidData);
    }
}

/// A fixed-header frame length that disagrees with the payload plus header.
#[test]
fn fixed_header_rejects_every_inconsistent_total_size() {
    let mut runner = proptest::test_runner::TestRunner::default();
    runner
        .run(&(0_usize..=256, 1_u32..=64), |(payload_len, excess)| {
            let wire = inconsistent_fixed_header_wire(payload_len, excess);
            let mut decoder = FixedHeaderFrameCodec::new(MAX_PAYLOAD_LEN).decoder();
            let mut buffer = BytesMut::from(wire.as_slice());
            let error = decoder
                .decode(&mut buffer)
                .expect_err("a mismatched frame length never decodes");
            prop_assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            prop_assert!(
                error.to_string().contains("invalid total size"),
                "unexpected error: {error}"
            );
            Ok(())
        })
        .expect("the inconsistent-size property holds");
}

/// The fixture's sequential identifiers use wrapping addition.
#[test]
fn sequential_fixture_matches_an_independent_reference_model() {
    let mut runner = proptest::test_runner::TestRunner::default();
    runner
        .run(
            &(
                any::<u32>(),
                prop::collection::vec(prop::collection::vec(any::<u8>(), 0..=16), 0..=8),
            ),
            |(base, payloads)| {
                let views: Vec<&[u8]> = payloads.iter().map(Vec::as_slice).collect();
                let fixture = sequential_fixed_header_wire(base, &views);
                prop_assert_eq!(fixture, reference_sequential_wire(base, &payloads));
                Ok(())
            },
        )
        .expect("the sequential-id property holds");
}

/// A short sequence that crosses the transaction-identifier wraparound.
///
/// Generated bases land on `u32::MAX - 1` with negligible probability, so this
/// fixes the boundary and compares every identifier with the reference model:
/// `u32::MAX - 1`, `u32::MAX`, then `0`.
#[test]
fn sequential_fixture_wraps_transaction_ids() {
    let base = u32::MAX - 1;
    let payloads = [b"a".to_vec(), b"bb".to_vec(), b"ccc".to_vec()];
    let views: Vec<&[u8]> = payloads.iter().map(Vec::as_slice).collect();
    assert_eq!(
        sequential_fixed_header_wire(base, &views),
        reference_sequential_wire(base, &payloads)
    );
}

/// Build a header whose frame length is deliberately too large.
#[expect(
    clippy::big_endian_bytes,
    reason = "literal wire vectors must spell the fixed header in network byte order"
)]
fn inconsistent_fixed_header_wire(payload_len: usize, excess: u32) -> Vec<u8> {
    let payload_len_u32 = u32::try_from(payload_len).expect("test payload length fits in u32");
    let frame_len = payload_len_u32 + FIXED_HEADER_LEN + excess;
    let mut wire = Vec::with_capacity(FIXED_HEADER_LEN as usize + payload_len);
    wire.extend_from_slice(&payload_len_u32.to_be_bytes());
    wire.extend_from_slice(&frame_len.to_be_bytes());
    wire.extend_from_slice(&0_u32.to_be_bytes());
    wire.extend_from_slice(&[0_u8; 8]);
    wire.resize(wire.len() + payload_len, 0);
    wire
}

/// Build a consistent fixed header that declares an oversized payload.
#[expect(
    clippy::big_endian_bytes,
    reason = "literal wire vectors must spell the fixed header in network byte order"
)]
fn declared_fixed_header_wire(declared_payload_len: usize) -> Vec<u8> {
    let declared = u32::try_from(declared_payload_len).expect("test payload length fits in u32");
    let mut wire = Vec::with_capacity(FIXED_HEADER_LEN as usize);
    wire.extend_from_slice(&declared.to_be_bytes());
    wire.extend_from_slice(&(declared + FIXED_HEADER_LEN).to_be_bytes());
    wire.extend_from_slice(&0_u32.to_be_bytes());
    wire.extend_from_slice(&[0_u8; 8]);
    wire
}

/// Build a `MySQL` header declaring more than the limit.
#[expect(
    clippy::little_endian_bytes,
    reason = "the MySQL classic packet header is little-endian"
)]
fn oversized_mysql_header(excess: usize) -> Vec<u8> {
    let declared = u32::try_from(MAX_PAYLOAD_LEN + excess).expect("test limit fits in u32");
    let mut wire = declared.to_le_bytes()[..3].to_vec();
    wire.push(0);
    wire
}

/// Reference model: concatenate frames with wrapping sequential identifiers.
#[expect(
    clippy::big_endian_bytes,
    reason = "the reference model spells the fixed header in network byte order"
)]
fn reference_sequential_wire(base: u32, payloads: &[Vec<u8>]) -> Vec<u8> {
    let mut wire = Vec::new();
    for (index, payload) in payloads.iter().enumerate() {
        let payload_len = u32::try_from(payload.len()).expect("test payload fits in u32");
        let frame_len = payload_len + FIXED_HEADER_LEN;
        let index_u32 = u32::try_from(index).expect("test payload count fits in u32");
        wire.extend_from_slice(&payload_len.to_be_bytes());
        wire.extend_from_slice(&frame_len.to_be_bytes());
        wire.extend_from_slice(&base.wrapping_add(index_u32).to_be_bytes());
        wire.extend_from_slice(&[0_u8; 8]);
        wire.extend_from_slice(payload);
    }
    wire
}
