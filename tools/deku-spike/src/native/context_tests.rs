//! Check that both directions reject conflicting envelope and layout metadata.

use super::{Context, NativeError, Vector, decode, encode, tests::BUDGETS};
use crate::vectors::VECTOR_CASES;

// The corpus owns static slices. Keep the payload identical while changing
// just the low byte of one length in the enclosing frame.
const fn shorter<const N: usize>(source: &[u8], offset: usize) -> [u8; N] {
    assert!(source.len() == N);
    let mut bytes = [0; N];
    bytes.copy_from_slice(source);
    bytes[offset] -= 1;
    bytes
}

fn assert_rejected(vector: &Vector, field: &str) {
    assert_eq!(
        decode(vector, BUDGETS),
        Err(NativeError::WrongContext),
        "{} decode {field}",
        vector.name
    );
    assert_eq!(
        encode(vector, BUDGETS),
        Err(NativeError::WrongContext),
        "{} encode {field}",
        vector.name
    );
}

#[test]
fn modbus_context_must_match_each_pdu_envelope() {
    const REQUEST: &[u8] = &shorter::<12>(VECTOR_CASES[4].wire, 5);
    const RESPONSE: &[u8] = &shorter::<13>(VECTOR_CASES[5].wire, 5);
    const EXCEPTION: &[u8] = &shorter::<9>(VECTOR_CASES[6].wire, 5);

    for (original, wire) in VECTOR_CASES[4..].iter().zip([REQUEST, RESPONSE, EXCEPTION]) {
        let Context::Modbus {
            transaction_id,
            unit_id,
        } = original.context
        else {
            panic!("expected Modbus envelope");
        };
        let mut vector = original.clone();
        vector.context = Context::Modbus {
            transaction_id: transaction_id ^ 1,
            unit_id,
        };
        assert_rejected(&vector, "transaction ID");
        vector.context = Context::Modbus {
            transaction_id,
            unit_id: unit_id ^ 1,
        };
        assert_rejected(&vector, "unit ID");
        vector.context = original.context;
        vector.wire = wire;
        assert_rejected(&vector, "MBAP length");
    }
}

#[test]
fn hotline_fields_and_parameters_require_the_matching_header() {
    for original in &VECTOR_CASES[1..4] {
        let Context::Hotline(header) = original.context else {
            panic!("expected Hotline header");
        };
        for (field, changed) in header.mismatches() {
            let mut vector = original.clone();
            vector.context = Context::Hotline(changed);
            assert_rejected(&vector, field);
        }
    }
}

#[test]
fn hotline_tagged_field_must_fit_the_declared_frame_data() {
    const SHORT_FRAME: &[u8] = &shorter::<42>(VECTOR_CASES[1].wire, 19);
    let mut vector = VECTOR_CASES[1].clone();
    // Keep the wire and supplied header in agreement so the field guard
    // alone catches the missing byte of capacity.
    vector.wire = SHORT_FRAME;
    let Context::Hotline(ref mut header) = vector.context else {
        panic!("expected Hotline header");
    };
    header.data_size -= 1;
    assert_rejected(&vector, "data size");
}
