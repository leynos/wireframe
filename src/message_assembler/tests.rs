//! Test hub for the message assembler.
//!
//! This module declares the child test modules. Header-parsing tests are
//! defined inline below. Series and state tests, budget and aggregate-admission
//! tests (including issue #991), declared-total and metadata-size tests,
//! running-total and expiry-index properties, and expiry-refusal tests each
//! live in a sibling file named by its `#[path]` attribute.

use std::io;

use bytes::{BufMut, BytesMut};
use rstest::rstest;

use super::{
    ContinuationFrameHeader,
    FirstFrameHeader,
    FrameHeader,
    FrameSequence,
    MessageAssembler,
    MessageKey,
    ParsedFrameHeader,
};
use crate::test_helpers::TestAssembler;

#[rstest]
#[case::first_frame_without_total(
    "first frame without total",
    build_first_header_payload(FirstHeaderSpec {
        flags: 0b0,
        message_key: 9,
        metadata_len: 2,
        body_len: 12,
        total_body_len: None,
    }),
    FrameHeader::First(FirstFrameHeader {
        message_key: MessageKey(9),
        metadata_len: 2,
        body_len: 12,
        total_body_len: None,
        is_last: false,
    }),
)]
#[case::first_frame_with_total_and_last(
    "first frame with total and last",
    build_first_header_payload(FirstHeaderSpec {
        flags: 0b11,
        message_key: 42,
        metadata_len: 0,
        body_len: 8,
        total_body_len: Some(64),
    }),
    FrameHeader::First(FirstFrameHeader {
        message_key: MessageKey(42),
        metadata_len: 0,
        body_len: 8,
        total_body_len: Some(64),
        is_last: true,
    }),
)]
#[case::continuation_frame_with_sequence(
    "continuation frame with sequence",
    build_continuation_header_payload(ContinuationHeaderSpec {
        flags: 0b10,
        message_key: 7,
        body_len: 16,
        sequence: Some(3),
    }),
    FrameHeader::Continuation(ContinuationFrameHeader {
        message_key: MessageKey(7),
        sequence: Some(FrameSequence(3)),
        body_len: 16,
        is_last: false,
    }),
)]
#[case::continuation_frame_without_sequence(
    "continuation frame without sequence",
    build_continuation_header_payload(ContinuationHeaderSpec {
        flags: 0b1,
        message_key: 11,
        body_len: 5,
        sequence: None,
    }),
    FrameHeader::Continuation(ContinuationFrameHeader {
        message_key: MessageKey(11),
        sequence: None,
        body_len: 5,
        is_last: true,
    }),
)]
fn parse_frame_headers(
    #[case] case_name: &'static str,
    #[case] payload: Vec<u8>,
    #[case] expected_header: FrameHeader,
) {
    let parsed = parse_header(&payload).expect("parse header-only payload");
    assert_eq!(parsed.header(), &expected_header, "case: {case_name}");
    assert_eq!(
        parsed.header_len(),
        payload.len(),
        "case (header-only payload): {case_name}"
    );

    let mut payload_with_body = payload.clone();
    payload_with_body.extend_from_slice(&[0xaa, 0xbb, 0xcc]);

    let parsed_with_body = parse_header(&payload_with_body).expect("parse header with body bytes");
    assert_eq!(
        parsed_with_body.header(),
        &expected_header,
        "case (with body bytes): {case_name}"
    );
    assert_eq!(
        parsed_with_body.header_len(),
        payload.len(),
        "case (with body bytes, header_len mismatch): {case_name}"
    );
    assert!(
        parsed_with_body.header_len() < payload_with_body.len(),
        "case (with body bytes, header_len not less than payload.len()): {case_name}"
    );
}

#[test]
fn short_header_errors() {
    let payload = vec![0x01];
    let err = TestAssembler
        .parse_frame_header(&payload)
        .expect_err("expected error");

    assert_eq!(
        err.kind(),
        io::ErrorKind::InvalidData,
        "err.kind() should equal io::ErrorKind::InvalidData"
    );
    assert_eq!(
        err.to_string(),
        "header too short",
        "err.to_string() should equal \"header too short\""
    );
}

#[test]
fn unknown_header_kind_errors() {
    let mut bytes = BytesMut::new();
    bytes.put_u8(0xff);
    bytes.put_u8(0x00);
    bytes.put_u64(0);
    let payload = bytes.to_vec();
    let err = TestAssembler
        .parse_frame_header(&payload)
        .expect_err("expected error");

    assert_eq!(
        err.kind(),
        io::ErrorKind::InvalidData,
        "err.kind() should equal io::ErrorKind::InvalidData"
    );
    assert_eq!(
        err.to_string(),
        "unknown header kind",
        "err.to_string() should equal \"unknown header kind\""
    );
}

#[derive(Clone, Copy)]
struct FirstHeaderSpec {
    flags: u8,
    message_key: u64,
    metadata_len: u16,
    body_len: u32,
    total_body_len: Option<u32>,
}

#[derive(Clone, Copy)]
struct ContinuationHeaderSpec {
    flags: u8,
    message_key: u64,
    body_len: u32,
    sequence: Option<u32>,
}

fn build_first_header_payload(spec: FirstHeaderSpec) -> Vec<u8> {
    let mut bytes = BytesMut::new();
    bytes.put_u8(0x01);
    bytes.put_u8(spec.flags);
    bytes.put_u64(spec.message_key);
    bytes.put_u16(spec.metadata_len);
    bytes.put_u32(spec.body_len);
    if let Some(total_body_len) = spec.total_body_len {
        bytes.put_u32(total_body_len);
    }
    bytes.to_vec()
}

fn build_continuation_header_payload(spec: ContinuationHeaderSpec) -> Vec<u8> {
    let mut bytes = BytesMut::new();
    bytes.put_u8(0x02);
    bytes.put_u8(spec.flags);
    bytes.put_u64(spec.message_key);
    bytes.put_u32(spec.body_len);
    if let Some(sequence) = spec.sequence {
        bytes.put_u32(sequence);
    }
    bytes.to_vec()
}

fn parse_header(payload: &[u8]) -> io::Result<ParsedFrameHeader> {
    TestAssembler.parse_frame_header(payload)
}

// =============================================================================
// MessageSeries tests (8.2.3/8.2.4) - see series_tests.rs
// =============================================================================

#[path = "series_tests.rs"]
mod series_tests;

// =============================================================================
// MessageAssemblyState tests (8.2.3/8.2.4) - see state_tests.rs
// =============================================================================

#[path = "state_tests.rs"]
mod state_tests;

// =============================================================================
// Budget enforcement tests (8.3.2) - see budget_tests.rs
// =============================================================================

#[path = "budget_tests.rs"]
mod budget_tests;

// =============================================================================
// Checked aggregate-admission arithmetic (issue #991) - see
// checked_budget_tests.rs
// =============================================================================

#[path = "checked_budget_tests.rs"]
mod checked_budget_tests;

// =============================================================================
// Declared total enforcement tests (issue #544) - see declared_total_tests.rs
// =============================================================================

#[path = "declared_total_tests.rs"]
mod declared_total_tests;

// =============================================================================
// Declared total properties (issue #544) - see declared_total_property_tests.rs
// =============================================================================

#[path = "declared_total_property_tests.rs"]
mod declared_total_property_tests;

// =============================================================================
// Metadata-inclusive size limit tests (issue #825) - see metadata_size_tests.rs
// =============================================================================

#[path = "metadata_size_tests.rs"]
mod metadata_size_tests;

// =============================================================================
// Metadata-inclusive size limit properties (issue #825) - see
// metadata_size_property_tests.rs
// =============================================================================

#[path = "metadata_size_property_tests.rs"]
mod metadata_size_property_tests;

// =============================================================================
// Running-total and expiry-index properties (issue #830) - see
// accounting_property_tests.rs
// =============================================================================

#[path = "state_accessors_property_tests.rs"]
mod state_accessors_property_tests;

// =============================================================================
// Earliest assembly deadline properties - see
// state_accessors_property_tests.rs
// =============================================================================

#[path = "accounting_property_tests.rs"]
mod accounting_property_tests;

// =============================================================================
// Rejection accounting properties (issue #988) - see
// accounting_rejection_property_tests.rs
// =============================================================================

#[path = "accounting_rejection_property_tests.rs"]
mod accounting_rejection_property_tests;

// =============================================================================
// Deadline-indexed expiry (issue #830) - see expiry_tests.rs
// =============================================================================

#[path = "expiry_tests.rs"]
mod expiry_tests;

// =============================================================================
// Checked aggregate admission (issue #991) - see checked_admission_tests.rs
// =============================================================================

#[path = "checked_admission_tests.rs"]
mod checked_admission_tests;

// =============================================================================
// Expiry and continuation-abort refusal (issue #991) - see
// expiry_refusal_tests.rs
// =============================================================================

#[path = "expiry_refusal_tests.rs"]
mod expiry_refusal_tests;
