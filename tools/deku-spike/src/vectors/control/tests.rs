//! Check independent generated reads, complete frame reconstruction and exact rejection reasons.

use super::{
    Cursor,
    Failure,
    Field,
    VECTOR_CASES,
    Value,
    decode_body,
    encode_wire,
    matches_expected,
    read_parameters,
    verify,
    writer::encode_value,
};

mod envelopes;
mod fragments;

#[test]
fn each_layout_matches_its_typed_value_and_reconstructs_the_complete_frame() {
    for vector in VECTOR_CASES {
        let body = &vector.wire[vector.body_range.clone()];
        let decoded = decode_body(vector, body).expect("decode independent body");
        assert!(matches_expected(vector.value, &decoded), "{}", vector.name);
        assert_eq!(
            encode_wire(vector).as_deref(),
            Ok(vector.wire),
            "{}",
            vector.name
        );
        assert_eq!(verify(vector), Ok(()), "{}", vector.name);
    }
}

#[test]
fn invalid_body_ranges_are_distinct_from_truncated_and_trailing_layouts() {
    let mut request = VECTOR_CASES[4].clone();
    for (range, reason) in [
        (7..13, Failure::InvalidLength),
        (7..11, Failure::Truncated),
        (6..12, Failure::TrailingBytes),
    ] {
        request.body_range = range;
        assert_eq!(verify(&request), Err(reason));
    }
}

#[test]
fn cursor_overflow_preserves_the_unread_suffix() {
    let mut cursor = Cursor::new(&[1, 2]);
    assert_eq!(cursor.take(1), Ok(&[1][..]));
    assert_eq!(cursor.take(usize::MAX), Err(Failure::InvalidLength));
    assert_eq!(cursor.take(1), Ok(&[2][..]));
}

#[test]
fn counts_require_complete_parameter_headers_and_values() {
    assert_eq!(
        read_parameters(&[0, 1, 0, 1, 0]),
        Err(Failure::InvalidLength)
    );
    assert_eq!(
        read_parameters(&[0, 1, 0, 1, 0, 1]),
        Err(Failure::Truncated)
    );
    assert_eq!(read_parameters(&[0, 0, 1]), Err(Failure::TrailingBytes));
}

#[test]
fn register_count_must_be_even_and_exhaust_the_response() {
    let response = &VECTOR_CASES[5];
    for body in [&[3, 1, 0][..], &[3, 0, 0, 1], &[3, 2]] {
        assert_eq!(decode_body(response, body), Err(Failure::InvalidLength));
    }
}

#[test]
fn decoded_value_mismatches_precede_writer_comparison() {
    let cases = [
        (
            1,
            Value::HotlineTaggedField {
                tag: 0x1234,
                value: b"another error",
            },
        ),
        (2, Value::HotlineParameters { fields: &[] }),
        (
            4,
            Value::ModbusReadRequest {
                function: 3,
                start_address: 0,
                quantity: 1,
            },
        ),
        (
            5,
            Value::ModbusReadResponse {
                function: 3,
                registers: &[0x1234],
            },
        ),
        (
            6,
            Value::ModbusException {
                function: 0x83,
                exception_code: 3,
            },
        ),
    ];
    for (index, value) in cases {
        let mut vector = VECTOR_CASES[index].clone();
        vector.value = value;
        assert_eq!(
            verify(&vector),
            Err(Failure::ValueMismatch),
            "{}",
            vector.name
        );
    }
}

#[test]
fn writer_detects_a_changed_count_outside_the_tagged_body() {
    const WRONG_COUNT: [u8; 42] = {
        let mut wire = [0; 42];
        wire.copy_from_slice(VECTOR_CASES[1].wire);
        wire[21] = 2;
        wire
    };
    let mut field = VECTOR_CASES[1].clone();
    field.wire = &WRONG_COUNT;
    assert_eq!(verify(&field), Err(Failure::EncodeMismatch));
}

#[test]
fn writer_rejects_counts_that_do_not_fit_their_wire_widths() {
    let overflow = usize::from(u16::MAX) + 1;
    let bytes = vec![0; overflow];
    let fields = vec![Field { tag: 1, value: &[] }; overflow];
    for value in [
        Value::HotlineTaggedField {
            tag: 1,
            value: &bytes,
        },
        Value::HotlineParameters { fields: &fields },
        Value::ModbusReadResponse {
            function: 3,
            registers: &[0; 128],
        },
    ] {
        assert_eq!(encode_value(value), Err(Failure::InvalidLength));
    }
}
