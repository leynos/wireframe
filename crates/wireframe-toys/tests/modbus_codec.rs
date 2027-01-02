//! Unit tables for the Modbus MBAP codec.
//!
//! Check how the decoder handles partial and invalid headers and how the
//! encoder carries transaction and unit identifiers into a read reply.

#![forbid(unsafe_code)]

use bytes::BytesMut;
use rstest::rstest;
use wireframe::adapter::{Decoded, NativeDecoder, NativeEncoder};
use wireframe_toys::modbus::{
    frame::{ModbusFrameError, ModbusPdu, ModbusResponseFrame, TransactionId, UnitId},
    framing::{ModbusDecoder, ModbusEncoder},
};

/// Decode one frame from `bytes`.
fn decode_frame(
    bytes: &[u8],
) -> Result<Decoded<wireframe_toys::modbus::frame::ModbusRequestFrame>, ModbusFrameError> {
    let mut buf = BytesMut::from(bytes);
    ModbusDecoder.decode(&mut buf)
}

#[test]
fn decodes_a_read_holding_registers_request() {
    let bytes = [0, 1, 0, 0, 0, 6, 0x11, 3, 0, 0, 0, 2];
    let decoded = decode_frame(&bytes);
    let Decoded::Frame(frame) = decoded.expect("valid request decodes") else {
        panic!("expected a complete frame");
    };
    assert_eq!(frame.header().transaction_id(), TransactionId::new(1));
    assert_eq!(frame.header().unit_id(), UnitId::new(0x11));
    assert_eq!(frame.header().length(), 6);
    assert_eq!(frame.pdu().as_bytes(), &[3, 0, 0, 0, 2]);
}

#[test]
fn incomplete_frame_needs_more_bytes() {
    let bytes = [0, 1, 0, 0, 0, 6, 0x11];
    assert!(matches!(decode_frame(&bytes), Ok(Decoded::NeedMoreBytes)));
    let prefix = bytes.get(..5).unwrap_or_default();
    assert!(matches!(decode_frame(prefix), Ok(Decoded::NeedMoreBytes)));
}

#[rstest]
#[case::protocol_id(&[0, 0, 0, 1, 0, 6, 1, 3, 0, 0, 0, 2], ModbusFrameError::InvalidProtocolId(1))]
#[case::zero_length(&[0, 0, 0, 0, 0, 0, 1], ModbusFrameError::LengthOutOfRange(0))]
#[case::too_long(&[0, 0, 0, 0, 1, 2, 1], ModbusFrameError::LengthOutOfRange(0x0102))]
#[case::length_one(&[0, 0, 0, 0, 0, 1, 1], ModbusFrameError::LengthOutOfRange(1))]
fn invalid_headers_are_rejected(#[case] bytes: &[u8], #[case] expected: ModbusFrameError) {
    assert_eq!(decode_frame(bytes), Err(expected));
}

#[test]
fn encodes_a_read_holding_registers_reply() {
    let frame = ModbusResponseFrame::new(
        TransactionId::new(1),
        UnitId::new(0x11),
        ModbusPdu::new(vec![3, 4, 0, 0, 0, 0]),
    );
    let mut out = BytesMut::new();
    ModbusEncoder
        .encode(frame, &mut out)
        .expect("encode succeeds");
    assert_eq!(out.as_ref(), &[0, 1, 0, 0, 0, 7, 0x11, 3, 4, 0, 0, 0, 0]);
}

#[test]
fn oversized_or_empty_pdu_is_rejected() {
    let empty = ModbusResponseFrame::new(
        TransactionId::new(1),
        UnitId::new(1),
        ModbusPdu::new(Vec::new()),
    );
    let mut out = BytesMut::new();
    assert_eq!(
        ModbusEncoder.encode(empty, &mut out),
        Err(ModbusFrameError::PduLengthOutOfRange(0))
    );
    let oversized = ModbusResponseFrame::new(
        TransactionId::new(1),
        UnitId::new(1),
        ModbusPdu::new(vec![0; 254]),
    );
    assert_eq!(
        ModbusEncoder.encode(oversized, &mut out),
        Err(ModbusFrameError::PduLengthOutOfRange(254))
    );
}
