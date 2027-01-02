//! Check rejection of malformed and inconsistent Hotline fragment sequences.

use super::super::{Failure, verify, verify_fragments};
use crate::vectors::{
    Context,
    HOTLINE_FIRST_FRAGMENT,
    HOTLINE_SECOND_FRAGMENT,
    VECTOR_CASES,
    Vector,
};

const fn copy_frame(source: &[u8]) -> [u8; 25] {
    let mut bytes = [0; 25];
    bytes.copy_from_slice(source);
    bytes
}

const FIRST: [u8; 25] = copy_frame(HOTLINE_FIRST_FRAGMENT);
const SECOND: [u8; 25] = copy_frame(HOTLINE_SECOND_FRAGMENT);

const fn with_byte(mut frame: [u8; 25], index: usize, value: u8) -> [u8; 25] {
    frame[index] = value;
    frame
}

const BAD_FLAGS: [u8; 25] = with_byte(FIRST, 0, 1);
const BAD_REPLY: [u8; 25] = with_byte(FIRST, 1, 1);
const INVALID_REPLY: [u8; 25] = with_byte(FIRST, 1, 2);
const BAD_TYPE: [u8; 25] = with_byte(FIRST, 3, 0x2b);
const BAD_TRANSACTION: [u8; 25] = with_byte(FIRST, 7, 0xee);
const BAD_ERROR: [u8; 25] = with_byte(FIRST, 11, 1);
const BAD_TOTAL: [u8; 25] = with_byte(FIRST, 15, 11);
const BAD_DATA_LENGTH: [u8; 25] = with_byte(FIRST, 19, 4);
const BAD_PAYLOAD: [u8; 25] = with_byte(SECOND, 24, b'!');
const TOTAL_11_SECOND: [u8; 25] = with_byte(SECOND, 15, 11);
const TRUNCATED: &[u8] = &[0; 19];

fn with_frames(vector: &Vector, frames: &'static [&'static [u8]]) -> Vector {
    let mut changed = vector.clone();
    changed.fragment_frames = Some(frames);
    changed
}

#[test]
fn matching_fragments_reassemble_the_exact_canonical_body() {
    let frames: &[&[u8]] = &[&FIRST, &SECOND];
    assert_eq!(verify(&with_frames(&VECTOR_CASES[3], frames)), Ok(()));
}

#[test]
fn each_fragment_header_context_field_must_match() {
    const CASES: [(&str, &[&[u8]]); 6] = [
        ("flags", &[&BAD_FLAGS, &SECOND]),
        ("reply marker", &[&BAD_REPLY, &SECOND]),
        ("transaction type", &[&BAD_TYPE, &SECOND]),
        ("transaction ID", &[&BAD_TRANSACTION, &SECOND]),
        ("error code", &[&BAD_ERROR, &SECOND]),
        ("total size", &[&BAD_TOTAL, &SECOND]),
    ];
    for (field, frames) in CASES {
        assert_eq!(
            verify(&with_frames(&VECTOR_CASES[3], frames)),
            Err(Failure::FragmentMismatch),
            "mismatched fragment {field} must fail",
        );
    }
}

#[test]
fn invalid_fragment_reply_marker_is_an_invalid_envelope() {
    let frames: &[&[u8]] = &[&INVALID_REPLY, &SECOND];
    assert_eq!(
        verify(&with_frames(&VECTOR_CASES[3], frames)),
        Err(Failure::InvalidEnvelope)
    );
}

#[test]
fn fragment_data_size_must_match_its_payload_length() {
    let frames: &[&[u8]] = &[&BAD_DATA_LENGTH, &SECOND];
    assert_eq!(
        verify(&with_frames(&VECTOR_CASES[3], frames)),
        Err(Failure::FragmentMismatch)
    );
}

#[test]
fn truncated_fragment_header_is_rejected() {
    let frames: &[&[u8]] = &[TRUNCATED, &SECOND];
    assert_eq!(
        verify(&with_frames(&VECTOR_CASES[3], frames)),
        Err(Failure::Truncated)
    );
}

#[test]
fn assembled_fragment_bytes_must_match_the_canonical_body() {
    let frames: &[&[u8]] = &[&FIRST, &BAD_PAYLOAD];
    assert_eq!(
        verify(&with_frames(&VECTOR_CASES[3], frames)),
        Err(Failure::FragmentMismatch)
    );
}

#[test]
fn fragment_sequence_must_reach_the_declared_total() {
    let frames: &[&[u8]] = &[&FIRST];
    assert_eq!(
        verify(&with_frames(&VECTOR_CASES[3], frames)),
        Err(Failure::FragmentMismatch)
    );
}

#[test]
fn fragment_sequence_cannot_exceed_the_declared_total() {
    let frames: &[&[u8]] = &[&FIRST, &SECOND, &FIRST];
    assert_eq!(
        verify(&with_frames(&VECTOR_CASES[3], frames)),
        Err(Failure::InvalidLength)
    );
}

#[test]
fn fragment_total_is_checked_independently_of_the_canonical_body() {
    let mut changed = VECTOR_CASES[3].clone();
    let Context::Hotline(mut context) = changed.context else {
        panic!("the fragmented fixture carries Hotline context");
    };
    context.total_size = 11;
    changed.context = Context::Hotline(context);
    changed.fragment_frames = Some(&[&BAD_TOTAL, &TOTAL_11_SECOND]);
    let body = &changed.wire[changed.body_range.clone()];
    assert_eq!(
        verify_fragments(&changed, body),
        Err(Failure::FragmentMismatch)
    );
}

#[test]
fn fragments_are_unsupported_for_a_non_hotline_vector() {
    let changed = with_frames(&VECTOR_CASES[4], &[]);
    assert!(matches!(changed.context, Context::Modbus { .. }));
    assert_eq!(verify(&changed), Err(Failure::UnsupportedLayout));
}
