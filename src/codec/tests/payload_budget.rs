//! Payload budgets reported by [`FrameCodec::max_payload_length`].
//!
//! A caller that sizes its own payload, such as the client's streaming send,
//! relies on the budget being the largest payload the encoder accepts. These
//! tests pin both halves for codecs whose wire format is narrower than the
//! configured limit: a payload of exactly the budget encodes, and one byte
//! more is rejected.

use bytes::{Bytes, BytesMut};
use rstest::rstest;

use super::*;
use crate::test_helpers::TestCodec;

/// Whether `codec` encodes a payload of `len` bytes.
fn encodes<F: FrameCodec>(codec: &F, len: usize) -> bool {
    let frame = codec.wrap_payload(Bytes::from(vec![0_u8; len]));
    codec.encoder().encode(frame, &mut BytesMut::new()).is_ok()
}

/// Assert that `expected` is both the reported budget and the encoder's
/// actual boundary.
fn assert_budget_is_the_encoder_boundary<F: FrameCodec>(codec: &F, expected: usize) {
    assert_eq!(
        codec.max_payload_length(),
        expected,
        "the reported payload budget"
    );
    assert!(
        encodes(codec, expected),
        "a payload of exactly the budget must encode"
    );
    assert!(
        !encodes(codec, expected + 1),
        "a payload one byte over the budget must be rejected"
    );
}

#[rstest]
#[case::configured_limit_is_tighter(1024, 1024)]
#[case::length_field_is_tighter(MAX_FRAME_LENGTH, 0xff_ff_ff)]
fn mysql_budget_respects_the_three_byte_length_field(
    #[case] configured: usize,
    #[case] expected: usize,
) {
    assert_budget_is_the_encoder_boundary(&MysqlFrameCodec::new(configured), expected);
}

#[rstest]
#[case::configured_limit_is_tighter(64, 64)]
#[case::length_field_is_tighter(1024, 255)]
fn test_codec_budget_respects_the_one_byte_length_field(
    #[case] configured: usize,
    #[case] expected: usize,
) {
    assert_budget_is_the_encoder_boundary(&TestCodec::new(configured), expected);
}

#[test]
fn fixed_header_budget_is_the_configured_limit_within_the_wire_format() {
    assert_budget_is_the_encoder_boundary(&FixedHeaderFrameCodec::new(128), 128);
}

/// Largest frame size a fixed-header frame's `u32` total-size field can declare.
const FIXED_HEADER_MAX_FRAME_SIZE: usize = u32::MAX as usize;

// Only the reported budget is checked here: exercising the encoder at this
// boundary would need a payload of nearly four gibibytes.
#[rstest]
#[case::frame_size_field_is_tighter(FIXED_HEADER_MAX_FRAME_SIZE)]
#[case::far_above_the_wire_format(usize::MAX)]
fn fixed_header_budget_leaves_room_for_the_header_in_the_frame_size_field(
    #[case] configured: usize,
) {
    let budget = FixedHeaderFrameCodec::new(configured).max_payload_length();

    assert_eq!(
        budget.checked_add(20),
        Some(FIXED_HEADER_MAX_FRAME_SIZE),
        "the largest payload plus the 20-byte header must exactly fill the u32 frame size"
    );
}

#[test]
fn length_delimited_budget_is_the_configured_limit() {
    assert_budget_is_the_encoder_boundary(&LengthDelimitedFrameCodec::new(128), 128);
}
