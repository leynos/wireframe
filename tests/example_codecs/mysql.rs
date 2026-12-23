//! Independent wire vectors for the `MySQL` classic packet-header example.
//!
//! The example implements only the 4-byte packet header and deliberately does
//! not reassemble continuation packets or empty terminator packets.

use bytes::{Bytes, BytesMut};
use tokio_util::codec::{Decoder, Encoder};
use wireframe::codec::{
    FrameCodec,
    examples::{MysqlFrame, MysqlFrameCodec},
};

/// Largest payload the three-byte length field can declare.
const MYSQL_MAX_PAYLOAD_LEN: usize = 0x00ff_ffff;

/// Build a literal classic packet header and payload.
fn mysql_wire(payload: &[u8], sequence_id: u8) -> Vec<u8> {
    let payload_len = u32::try_from(payload.len()).expect("test payload fits in u32");
    let mut wire = vec![
        (payload_len & 0xff) as u8,
        ((payload_len >> 8) & 0xff) as u8,
        ((payload_len >> 16) & 0xff) as u8,
        sequence_id,
    ];
    wire.extend_from_slice(payload);
    wire
}

#[test]
fn mysql_codec_encoder_writes_literal_packet_header() {
    let codec = MysqlFrameCodec::new(4096);
    let frame = MysqlFrame {
        sequence_id: 7,
        payload: Bytes::from_static(b"abc"),
    };

    let mut encoder = codec.encoder();
    let mut wire = BytesMut::new();
    encoder.encode(frame, &mut wire).expect("encode frame");

    assert_eq!(
        wire.as_ref(),
        &[0x03, 0x00, 0x00, 0x07, b'a', b'b', b'c'][..]
    );
}

#[test]
fn mysql_codec_decoder_reads_all_three_length_bytes() {
    let codec = MysqlFrameCodec::new(MYSQL_MAX_PAYLOAD_LEN);
    let payload = vec![0x5a_u8; 0x0001_0203];
    let wire = mysql_wire(&payload, 9);

    let mut buffer = BytesMut::from(wire.as_slice());
    let frame = codec
        .decoder()
        .decode(&mut buffer)
        .expect("decode frame")
        .expect("missing frame");

    assert!(buffer.is_empty(), "unexpected trailing bytes");
    assert_eq!(frame.sequence_id, 9);
    assert_eq!(MysqlFrameCodec::correlation_id(&frame), Some(9));
    assert_eq!(frame.payload.len(), 0x0001_0203);
    assert!(frame.payload.iter().all(|byte| *byte == 0x5a));
}

#[test]
fn mysql_codec_encodes_the_24_bit_length_ceiling() {
    let codec = MysqlFrameCodec::new(MYSQL_MAX_PAYLOAD_LEN);
    let frame = MysqlFrame {
        sequence_id: 1,
        payload: Bytes::from(vec![0_u8; MYSQL_MAX_PAYLOAD_LEN]),
    };

    let mut encoder = codec.encoder();
    let mut wire = BytesMut::new();
    encoder
        .encode(frame, &mut wire)
        .expect("encode ceiling payload");

    let header = wire.get(..4).expect("encoded header");
    assert_eq!(header, &[0xff, 0xff, 0xff, 0x01][..]);
    assert_eq!(wire.len(), MYSQL_MAX_PAYLOAD_LEN + 4);
}

#[test]
fn mysql_codec_decodes_a_full_packet_and_an_empty_packet_separately() {
    let codec = MysqlFrameCodec::new(MYSQL_MAX_PAYLOAD_LEN);
    let payload = vec![0x00_u8; MYSQL_MAX_PAYLOAD_LEN];
    let wire = mysql_wire(&payload, 0);
    // An empty packet follows the continuation-sized packet. The example
    // codec does not reassemble them, so each must decode as its own frame.
    let mut buffer = BytesMut::from(wire.as_slice());
    buffer.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);

    let mut decoder = codec.decoder();
    let first = decoder
        .decode(&mut buffer)
        .expect("decode first frame")
        .expect("missing first frame");
    let second = decoder
        .decode(&mut buffer)
        .expect("decode second frame")
        .expect("missing second frame");

    assert!(buffer.is_empty(), "unexpected trailing bytes");
    assert_eq!(first.payload.len(), MYSQL_MAX_PAYLOAD_LEN);
    assert!(second.payload.is_empty());
    assert_eq!(second.sequence_id, 1);
}
