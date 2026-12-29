//! Require named failures for malformed Hotline and Modbus envelopes.

use super::super::{Failure, verify};
use crate::vectors::{Context, HotlineHeader, Protocol, VECTOR_CASES, Value, Vector};

const fn copy_bytes<const N: usize>(source: &[u8]) -> [u8; N] {
    let mut bytes = [0; N];
    let mut index = 0;
    while index < N && index < source.len() {
        bytes[index] = source[index];
        index += 1;
    }
    bytes
}

const fn replace_u16<const N: usize>(mut bytes: [u8; N], offset: usize, value: u16) -> [u8; N] {
    let [high, low] = value.to_be_bytes();
    bytes[offset] = high;
    bytes[offset + 1] = low;
    bytes
}

const fn replace_u32<const N: usize>(mut bytes: [u8; N], offset: usize, value: u32) -> [u8; N] {
    let [a, b, c, d] = value.to_be_bytes();
    bytes[offset] = a;
    bytes[offset + 1] = b;
    bytes[offset + 2] = c;
    bytes[offset + 3] = d;
    bytes
}

const HOTLINE_HEADER: [u8; 20] = copy_bytes::<20>(VECTOR_CASES[0].wire);
const HOTLINE_FRAME: [u8; 42] = copy_bytes::<42>(VECTOR_CASES[1].wire);
const HOTLINE_BAD_REPLY_MARKER: [u8; 20] = {
    let mut bytes = HOTLINE_HEADER;
    bytes[1] = 2;
    bytes
};
const HOTLINE_HEADER_WITH_TRAILING_BYTE: [u8; 21] = copy_bytes::<21>(VECTOR_CASES[0].wire);
const HOTLINE_SHORT_HEADER: [u8; 19] = copy_bytes::<19>(VECTOR_CASES[0].wire);
const HOTLINE_DATA_SIZE_TOO_SMALL: [u8; 42] = replace_u32(HOTLINE_FRAME, 16, 21);
const HOTLINE_TOTAL_SIZE_TOO_SMALL: [u8; 42] = replace_u32(HOTLINE_FRAME, 12, 21);
const HOTLINE_TOTAL_SIZE_TOO_LARGE: [u8; 42] = replace_u32(HOTLINE_FRAME, 12, 65_537);

const MODBUS_REQUEST: [u8; 12] = copy_bytes::<12>(VECTOR_CASES[4].wire);
const MODBUS_BAD_TRANSACTION: [u8; 12] = replace_u16(MODBUS_REQUEST, 0, 1);
const MODBUS_BAD_PROTOCOL_ID: [u8; 12] = replace_u16(MODBUS_REQUEST, 2, 1);
const MODBUS_BAD_LENGTH: [u8; 12] = replace_u16(MODBUS_REQUEST, 4, 5);
const MODBUS_BAD_UNIT_ID: [u8; 12] = {
    let mut bytes = MODBUS_REQUEST;
    bytes[6] = 0x12;
    bytes
};
const MODBUS_TRUNCATED_HEADER: [u8; 6] = copy_bytes::<6>(VECTOR_CASES[4].wire);
const MODBUS_LENGTH_BELOW_MINIMUM: [u8; 7] = [0, 0, 0, 0, 0, 1, 0x11];
const MODBUS_LENGTH_ABOVE_MAXIMUM: [u8; 261] = {
    let mut bytes = [0; 261];
    bytes[5] = 255;
    bytes[6] = 0x11;
    bytes
};

fn altered_wire(vector: &Vector, name: &'static str, wire: &'static [u8]) -> Vector {
    let mut altered = vector.clone();
    altered.name = name;
    altered.wire = wire;
    altered
}

fn altered_context(vector: &Vector, context: Context) -> Vector {
    let mut altered = vector.clone();
    altered.context = context;
    altered
}

fn expect_failure(vector: &Vector, expected: Failure) {
    assert_eq!(verify(vector), Err(expected), "{}", vector.name);
}

fn hotline_context(vector: &Vector) -> HotlineHeader {
    if let Context::Hotline(header) = vector.context {
        header
    } else {
        panic!("expected a Hotline vector")
    }
}

#[test]
fn rejects_invalid_hotline_reply_marker() {
    let vector = altered_wire(
        &VECTOR_CASES[0],
        "invalid reply marker",
        &HOTLINE_BAD_REPLY_MARKER,
    );
    expect_failure(&vector, Failure::InvalidEnvelope);
}

#[test]
fn rejects_truncated_and_trailing_hotline_headers() {
    let truncated = altered_wire(&VECTOR_CASES[0], "truncated header", &HOTLINE_SHORT_HEADER);
    expect_failure(&truncated, Failure::Truncated);

    let trailing = altered_wire(
        &VECTOR_CASES[0],
        "header with a trailing byte",
        &HOTLINE_HEADER_WITH_TRAILING_BYTE,
    );
    expect_failure(&trailing, Failure::TrailingBytes);

    let body = altered_wire(
        &VECTOR_CASES[1],
        "truncated Hotline body header",
        &HOTLINE_SHORT_HEADER,
    );
    expect_failure(&body, Failure::Truncated);
}

#[test]
fn rejects_a_hotline_header_value_mismatch() {
    let mut vector = VECTOR_CASES[0].clone();
    let Value::HotlineHeader(mut expected) = vector.value else {
        panic!("expected header fixture")
    };
    expected.transaction_id ^= 1;
    vector.value = Value::HotlineHeader(expected);
    expect_failure(&vector, Failure::ContextMismatch);
}

#[test]
fn rejects_each_hotline_context_field_mismatch() {
    let vector = &VECTOR_CASES[1];
    let header = hotline_context(vector);
    for (field, context) in header.mismatches() {
        let mismatched = altered_context(vector, Context::Hotline(context));
        assert_eq!(
            verify(&mismatched),
            Err(Failure::ContextMismatch),
            "{field}"
        );
    }
}

#[test]
fn rejects_inconsistent_hotline_sizes_even_when_context_matches() {
    let original = &VECTOR_CASES[1];
    let header = hotline_context(original);
    let cases = [
        (
            "short declared data size",
            &HOTLINE_DATA_SIZE_TOO_SMALL,
            HotlineHeader {
                data_size: 21,
                ..header
            },
        ),
        (
            "total size below data size",
            &HOTLINE_TOTAL_SIZE_TOO_SMALL,
            HotlineHeader {
                total_size: 21,
                ..header
            },
        ),
        (
            "oversized total size",
            &HOTLINE_TOTAL_SIZE_TOO_LARGE,
            HotlineHeader {
                total_size: 65_537,
                ..header
            },
        ),
    ];
    for (name, wire, context) in cases {
        let mut vector = altered_wire(original, name, wire);
        vector.context = Context::Hotline(context);
        expect_failure(&vector, Failure::InvalidEnvelope);
    }
}

#[test]
fn rejects_short_modbus_envelopes() {
    let vector = altered_wire(
        &VECTOR_CASES[4],
        "truncated MBAP header",
        &MODBUS_TRUNCATED_HEADER,
    );
    expect_failure(&vector, Failure::Truncated);
}

#[test]
fn rejects_each_modbus_envelope_field_mismatch() {
    for (name, wire) in [
        ("transaction ID", &MODBUS_BAD_TRANSACTION[..]),
        ("protocol ID", &MODBUS_BAD_PROTOCOL_ID[..]),
        ("declared length", &MODBUS_BAD_LENGTH[..]),
        ("unit ID", &MODBUS_BAD_UNIT_ID[..]),
    ] {
        let vector = altered_wire(&VECTOR_CASES[4], name, wire);
        assert_eq!(verify(&vector), Err(Failure::ContextMismatch), "{name}");
    }
}

#[test]
fn rejects_modbus_lengths_outside_protocol_bounds() {
    let too_short = altered_wire(
        &VECTOR_CASES[4],
        "MBAP length below minimum",
        &MODBUS_LENGTH_BELOW_MINIMUM,
    );
    expect_failure(&too_short, Failure::ContextMismatch);

    let too_long = altered_wire(
        &VECTOR_CASES[4],
        "MBAP length above maximum",
        &MODBUS_LENGTH_ABOVE_MAXIMUM,
    );
    expect_failure(&too_long, Failure::ContextMismatch);
}

#[test]
fn rejects_unsupported_protocol_context_pairs() {
    let no_modbus_context = altered_context(&VECTOR_CASES[4], Context::None);
    expect_failure(&no_modbus_context, Failure::UnsupportedLayout);

    let mut wrong_protocol = altered_context(
        &VECTOR_CASES[4],
        Context::Modbus {
            transaction_id: 0,
            unit_id: 0x11,
        },
    );
    wrong_protocol.protocol = Protocol::Hotline;
    expect_failure(&wrong_protocol, Failure::UnsupportedLayout);
}
