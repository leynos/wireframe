//! Payload hand-over from a decoded frame to a mutable buffer.
//!
//! [`FrameCodec::into_payload_buffer`] is what the client calls for every
//! received frame, so the tests pin both halves of its contract: the provided
//! implementation yields exactly the frame's payload for any codec, and the
//! default codec's override reuses storage it solely owns.

use bytes::Bytes;
use rstest::rstest;

use super::*;

/// Wrap `payload` with `codec` and take it back out as a mutable buffer.
fn payload_through<F: FrameCodec>(codec: &F, payload: &'static [u8]) -> BytesMut {
    F::into_payload_buffer(codec.wrap_payload(Bytes::from_static(payload)))
}

#[rstest]
#[case::empty(b"")]
#[case::short(b"ping")]
#[case::header_like(b"\x00\x00\x00\x04abcd")]
fn provided_payload_buffer_holds_only_the_payload(#[case] payload: &'static [u8]) {
    assert_eq!(
        payload_through(&FixedHeaderFrameCodec::new(64), payload).as_ref(),
        payload,
        "the FixedHeader frame's metadata must not leak into the payload buffer"
    );
    assert_eq!(
        payload_through(&MysqlFrameCodec::new(64), payload).as_ref(),
        payload,
        "the MySQL frame's sequence number must not leak into the payload buffer"
    );
    assert_eq!(
        payload_through(&LengthDelimitedFrameCodec::new(64), payload).as_ref(),
        payload,
        "the default codec's frame is its payload"
    );
}

#[test]
fn payload_buffer_is_independent_of_other_frame_handles() {
    let codec = MysqlFrameCodec::new(64);
    let frame = codec.wrap_payload(Bytes::from_static(b"ping"));
    let retained = frame.clone();

    let mut buffer = MysqlFrameCodec::into_payload_buffer(frame);
    buffer.extend_from_slice(b"!");

    assert_eq!(buffer.as_ref(), b"ping!");
    assert_eq!(
        MysqlFrameCodec::frame_payload(&retained),
        b"ping",
        "mutating the buffer must not change a frame that shares the payload"
    );
}

#[test]
fn length_delimited_payload_buffer_reuses_uniquely_owned_storage() {
    let payload = Bytes::from(vec![7_u8; 32]);
    let storage = payload.as_ptr();

    let buffer = LengthDelimitedFrameCodec::into_payload_buffer(payload);

    assert_eq!(
        buffer.as_ptr(),
        storage,
        "a solely owned frame should become its buffer without a copy"
    );
}

#[test]
fn length_delimited_payload_buffer_copies_shared_storage() {
    let payload = Bytes::from(vec![7_u8; 32]);
    let retained = payload.clone();

    let mut buffer = LengthDelimitedFrameCodec::into_payload_buffer(payload);
    buffer.fill(1);

    assert_eq!(
        retained.as_ref(),
        [7_u8; 32].as_slice(),
        "a shared frame must be copied so the other handle is not rewritten"
    );
}
