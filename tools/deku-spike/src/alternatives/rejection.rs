//! Exercise the comparison readers independently of the shared envelope checks.

use super::{Observed, assert_outer_context, bin_proto_backend, binrw_backend, wire_rs_backend};
use crate::vectors::{Context, HOTLINE_BAD_REPLY_MARKER, VECTOR_CASES, Vector};

type Decode = fn(&Vector) -> Result<Observed, String>;

fn require_error(decode: Decode, vector: &Vector, expected: &str) {
    let error = decode(vector).expect_err("malformed layout must be rejected");
    assert!(
        error.contains(expected),
        "expected {expected:?}, got {error:?}"
    );
}

#[test]
fn each_reader_rejects_an_invalid_reply_marker() {
    let mut header = VECTOR_CASES[0].clone();
    header.wire = &HOTLINE_BAD_REPLY_MARKER;
    for decode in [
        binrw_backend::decode as Decode,
        bin_proto_backend::decode,
        wire_rs_backend::decode,
    ] {
        require_error(decode, &header, "invalid Hotline reply marker 2");
    }
}

const fn response(count: u8) -> [u8; 13] {
    let mut wire = [0; 13];
    wire.copy_from_slice(VECTOR_CASES[5].wire);
    wire[8] = count;
    wire
}

#[test]
fn odd_count_fails_even_when_integer_division_would_consume_every_register() {
    const ODD: [u8; 13] = response(5);
    let mut vector = VECTOR_CASES[5].clone();
    vector.wire = &ODD;
    require_error(binrw_backend::decode, &vector, "is_multiple_of");
    require_error(bin_proto_backend::decode, &vector, "assertion failed");
    require_error(
        wire_rs_backend::decode,
        &vector,
        "response byte count is odd",
    );
}

#[test]
fn each_reader_rejects_an_unconsumed_register() {
    const SHORT: [u8; 13] = response(2);
    let mut vector = VECTOR_CASES[5].clone();
    vector.wire = &SHORT;
    require_error(binrw_backend::decode, &vector, "consumed 4 of 6 bytes");
    require_error(
        bin_proto_backend::decode,
        &vector,
        "buffer underrun: read 32 of 48 bits",
    );
    require_error(wire_rs_backend::decode, &vector, "ExtraBytes");
}

fn require_context_error(vector: &Vector, reason: &str) {
    assert_eq!(
        assert_outer_context(vector),
        Err(format!("{} {reason}", vector.name))
    );
}

#[test]
fn outer_checks_reject_wrong_ranges_and_context() {
    let mut header = VECTOR_CASES[0].clone();
    header.body_range = 1..20;
    require_context_error(&header, "has an invalid Hotline header range");
    let mut field = VECTOR_CASES[1].clone();
    field.body_range.start = 20;
    require_context_error(&field, "has an invalid Hotline body range");
    let mut parameters = VECTOR_CASES[2].clone();
    parameters.body_range.end -= 1;
    require_context_error(&parameters, "has an invalid Hotline body range");
    let mut request = VECTOR_CASES[4].clone();
    request.context = Context::Modbus {
        transaction_id: 1,
        unit_id: 0x11,
    };
    require_context_error(&request, "Modbus context does not match wire");
    require_error(
        wire_rs_backend::decode,
        &request,
        "Modbus context does not match wire",
    );
    request.context = Context::None;
    require_context_error(&request, "has incompatible value and context");
}

#[test]
fn outer_checks_reject_malformed_hotline_metadata() {
    const BAD_MARKER: [u8; 42] = changed_field(1, 2);
    const BAD_COUNT: [u8; 42] = changed_field(21, 2);
    let mut field = VECTOR_CASES[1].clone();
    field.wire = &BAD_MARKER;
    assert_eq!(
        assert_outer_context(&field),
        Err("invalid Hotline reply marker 2".into())
    );
    field.wire = &BAD_COUNT;
    require_context_error(&field, "tagged field does not have one parameter");
    field.wire = VECTOR_CASES[1].wire;
    if let Context::Hotline(ref mut context) = field.context {
        context.flags ^= 1;
    }
    require_context_error(&field, "Hotline context does not match wire");
    require_error(
        wire_rs_backend::decode,
        &field,
        "Hotline context does not match wire",
    );
}

const fn changed_field(index: usize, byte: u8) -> [u8; 42] {
    let mut wire = [0; 42];
    wire.copy_from_slice(VECTOR_CASES[1].wire);
    wire[index] = byte;
    wire
}

#[test]
fn matching_headers_do_not_excuse_missing_payload_bytes() {
    for (index, reason) in [
        (1, "Hotline data size does not match frame"),
        (2, "Hotline data size does not match body"),
    ] {
        let mut vector = VECTOR_CASES[index].clone();
        vector.wire = &vector.wire[..vector.wire.len() - 1];
        vector.body_range.end -= 1;
        require_context_error(&vector, reason);
    }
}

#[test]
fn short_envelopes_fail_before_field_access() {
    for (index, length, protocol) in [(1, 19, "Hotline"), (4, 6, "Modbus TCP")] {
        let mut vector = VECTOR_CASES[index].clone();
        vector.wire = &vector.wire[..length];
        assert_eq!(
            assert_outer_context(&vector),
            Err(format!("{protocol} frame has {length} header bytes"))
        );
    }
}
