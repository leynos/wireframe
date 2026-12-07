//! Codec fixture functions for generating valid and invalid custom
//! fixed-header wire bytes.
//!
//! These helpers produce raw byte sequences suitable for feeding to
//! [`decode_frames_with_codec`](super::decode_frames_with_codec) or directly
//! to a `FixedHeaderAdapter` decoder. The layout is a custom 20-byte fixed
//! header, not the Hotline protocol header: payload length, frame length,
//! transaction identifier and eight reserved bytes. Four categories of
//! fixtures are provided:
//!
//! - **Valid frames** — well-formed wire bytes that decode cleanly.
//! - **Invalid frames** — wire bytes triggering decoder errors (oversized payloads, mismatched
//!   sizes).
//! - **Incomplete frames** — truncated data that causes trailing-byte errors.
//! - **Correlation metadata** — multi-frame sequences with specific transaction IDs for correlation
//!   testing.
//!
//! Fixtures construct raw bytes directly rather than using the tokio-util
//! encoder, ensuring they are independent of the encoder implementation and
//! can represent malformed data that the encoder would reject.

mod internal;

use bytes::Bytes;
use internal::{
    FIXED_HEADER_LEN,
    FixedHeaderWireFixture,
    FrameLengthPolicy,
    append_fixed_header,
    build_fixed_header_wire,
    u32_from_usize,
};
use wireframe::codec::{
    FrameCodec,
    examples::{FixedHeaderFrame, FixedHeaderFrameCodec},
};

/// A transaction identifier for custom fixed-header frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransactionId(pub u32);

impl From<u32> for TransactionId {
    fn from(value: u32) -> Self { Self(value) }
}

/// Maximum permitted frame length for a fixed-header codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaxFrameLength(pub usize);

impl From<usize> for MaxFrameLength {
    fn from(value: usize) -> Self { Self(value) }
}

/// Payload length in bytes for a fixed-header frame fixture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PayloadLength(pub usize);

impl From<usize> for PayloadLength {
    fn from(value: usize) -> Self { Self(value) }
}

/// Build a single valid fixed-header frame as raw wire bytes.
///
/// Writes the 20-byte header (payload length, frame length, transaction
/// identifier, 8 reserved zero bytes) followed by `payload`.
///
/// # Examples
///
/// ```rust
/// use wireframe::codec::examples::FixedHeaderFrameCodec;
/// use wireframe_testing::{decode_frames_with_codec, valid_fixed_header_wire};
///
/// let wire = valid_fixed_header_wire(b"hello", 7);
/// let codec = FixedHeaderFrameCodec::new(4096);
/// let frames = decode_frames_with_codec(&codec, &wire).expect("valid fixture should decode");
/// assert_eq!(frames.len(), 1);
/// ```
#[must_use]
pub fn valid_fixed_header_wire(
    payload: &[u8],
    transaction_id: impl Into<TransactionId>,
) -> Vec<u8> {
    build_fixed_header_wire(FixedHeaderWireFixture {
        payload,
        transaction_id: transaction_id.into(),
        payload_len: payload.len(),
        frame_length_policy: FrameLengthPolicy::Matching,
    })
}

/// Return a typed [`FixedHeaderFrame`] with the given payload and transaction ID.
///
/// Useful when a test needs to inspect frame metadata without going through
/// the wire-encode/decode cycle.
///
/// # Examples
///
/// ```rust
/// use wireframe_testing::valid_fixed_header_frame;
///
/// let frame = valid_fixed_header_frame(b"data", 42);
/// assert_eq!(frame.transaction_id, 42);
/// assert_eq!(&*frame.payload, b"data");
/// ```
#[must_use]
pub fn valid_fixed_header_frame(
    payload: &[u8],
    transaction_id: impl Into<TransactionId>,
) -> FixedHeaderFrame {
    let resolved_transaction_id = transaction_id.into().0;
    let codec = FixedHeaderFrameCodec::new(payload.len());
    let mut frame = codec.wrap_payload(Bytes::copy_from_slice(payload));
    frame.transaction_id = resolved_transaction_id;
    frame
}

/// Build a fixed-header frame whose payload length exceeds `max_frame_length`
/// by one byte.
///
/// The decoder rejects frames where the declared payload length is greater
/// than `max_frame_length` with an
/// `InvalidData("payload too large")` error.
///
/// # Examples
///
/// ```rust
/// use wireframe::codec::examples::FixedHeaderFrameCodec;
/// use wireframe_testing::{decode_frames_with_codec, oversized_fixed_header_wire};
///
/// let wire = oversized_fixed_header_wire(64);
/// let codec = FixedHeaderFrameCodec::new(64);
/// let err =
///     decode_frames_with_codec(&codec, &wire).expect_err("oversized frame should be rejected");
/// assert!(err.to_string().contains("payload too large"));
/// ```
#[must_use]
pub fn oversized_fixed_header_wire(max_frame_length: impl Into<MaxFrameLength>) -> Vec<u8> {
    let resolved_max = max_frame_length.into().0;
    let oversized_len = resolved_max.saturating_add(1);
    let payload = vec![0xab; oversized_len];
    build_fixed_header_wire(FixedHeaderWireFixture {
        payload: &payload,
        transaction_id: TransactionId(0),
        payload_len: oversized_len,
        frame_length_policy: FrameLengthPolicy::Matching,
    })
}

/// Build a fixed-header frame with a mismatched frame-length field.
///
/// The header's frame length is set to `payload_len + 21` (one byte more than
/// the correct value of `payload_len + 20`). The decoder rejects this with an
/// `InvalidData("invalid total size")` error.
///
/// # Examples
///
/// ```rust
/// use wireframe::codec::examples::FixedHeaderFrameCodec;
/// use wireframe_testing::{decode_frames_with_codec, mismatched_total_size_wire};
///
/// let wire = mismatched_total_size_wire(b"test");
/// let codec = FixedHeaderFrameCodec::new(4096);
/// let err = decode_frames_with_codec(&codec, &wire)
///     .expect_err("mismatched frame length should be rejected");
/// assert!(err.to_string().contains("invalid total size"));
/// ```
#[must_use]
pub fn mismatched_total_size_wire(payload: &[u8]) -> Vec<u8> {
    build_fixed_header_wire(FixedHeaderWireFixture {
        payload,
        transaction_id: TransactionId(0),
        payload_len: payload.len(),
        frame_length_policy: FrameLengthPolicy::OffByOne,
    })
}

/// Return fewer than 20 bytes — a truncated fixed header.
///
/// The decoder returns `Ok(None)` for this input (not enough bytes to parse
/// the header). When passed to
/// [`decode_frames_with_codec`](super::decode_frames_with_codec), the
/// `decode_eof` call reports the truncation as a structured end-of-file
/// error naming the missing header bytes.
///
/// # Examples
///
/// ```rust
/// use wireframe::codec::examples::FixedHeaderFrameCodec;
/// use wireframe_testing::{decode_frames_with_codec, truncated_fixed_header};
///
/// let wire = truncated_fixed_header();
/// let codec = FixedHeaderFrameCodec::new(4096);
/// let err = decode_frames_with_codec(&codec, &wire)
///     .expect_err("truncated header should cause a decode error");
/// assert!(err.to_string().contains("premature EOF during header"));
/// ```
#[must_use]
pub fn truncated_fixed_header() -> Vec<u8> {
    // 10 bytes — enough to look like the start of a header but too short
    // for the decoder to extract the full 20-byte header.
    vec![0; 10]
}

/// Return a valid fixed header claiming `payload_len` bytes of payload, but
/// provide only half the payload bytes.
///
/// The decoder returns `Ok(None)` because the buffer is shorter than the
/// declared frame length. When passed to
/// [`decode_frames_with_codec`](super::decode_frames_with_codec), the
/// `decode_eof` call reports the truncation as a structured end-of-file
/// error naming the payload bytes that never arrived.
///
/// # Examples
///
/// ```rust
/// use wireframe::codec::examples::FixedHeaderFrameCodec;
/// use wireframe_testing::{decode_frames_with_codec, truncated_fixed_header_payload};
///
/// let wire = truncated_fixed_header_payload(100);
/// let codec = FixedHeaderFrameCodec::new(4096);
/// let err = decode_frames_with_codec(&codec, &wire)
///     .expect_err("truncated payload should cause a decode error");
/// assert!(
///     err.to_string()
///         .contains("premature EOF: 50 bytes of 100 byte frame")
/// );
/// ```
#[must_use]
pub fn truncated_fixed_header_payload(payload_len: impl Into<PayloadLength>) -> Vec<u8> {
    // Clamp to at least 1 so the header always claims more payload than
    // the buffer provides, guaranteeing a genuinely truncated frame.
    let declared_len = payload_len.into().0.max(1);
    let header = internal::FixedHeaderFields {
        payload_len: u32_from_usize(declared_len),
        frame_len: u32_from_usize(declared_len.saturating_add(FIXED_HEADER_LEN)),
        transaction_id: TransactionId(0),
    };

    let half_payload = declared_len >> 1;
    let mut buf = Vec::with_capacity(FIXED_HEADER_LEN + half_payload);
    append_fixed_header(&mut buf, header);
    buf.extend_from_slice(&vec![0xcc; half_payload]);
    buf
}

/// Encode multiple fixed-header frames sharing the same `transaction_id`.
///
/// Suitable for verifying that correlation ID propagation works across frame
/// sequences. All frames in the returned byte vector carry the same
/// transaction identifier.
///
/// # Examples
///
/// ```rust
/// use wireframe::codec::examples::FixedHeaderFrameCodec;
/// use wireframe_testing::{correlated_fixed_header_wire, decode_frames_with_codec};
///
/// let wire = correlated_fixed_header_wire(42, &[b"a", b"b"]);
/// let codec = FixedHeaderFrameCodec::new(4096);
/// let frames =
///     decode_frames_with_codec(&codec, &wire).expect("correlated fixtures should decode");
/// assert_eq!(frames.len(), 2);
/// assert!(frames.iter().all(|f| f.transaction_id == 42));
/// ```
#[must_use]
pub fn correlated_fixed_header_wire(
    transaction_id: impl Into<TransactionId>,
    payloads: &[&[u8]],
) -> Vec<u8> {
    let resolved_transaction_id = transaction_id.into().0;
    let mut buf = Vec::new();
    for payload in payloads {
        buf.extend_from_slice(&valid_fixed_header_wire(payload, resolved_transaction_id));
    }
    buf
}

/// Encode multiple fixed-header frames with incrementing transaction IDs.
///
/// The first frame carries `base_transaction_id`, the second
/// `base_transaction_id + 1`, and so on. Suitable for verifying frame
/// ordering or sequential correlation.
///
/// # Examples
///
/// ```rust
/// use wireframe::codec::examples::FixedHeaderFrameCodec;
/// use wireframe_testing::{decode_frames_with_codec, sequential_fixed_header_wire};
///
/// let wire = sequential_fixed_header_wire(10, &[b"x", b"y", b"z"]);
/// let codec = FixedHeaderFrameCodec::new(4096);
/// let frames =
///     decode_frames_with_codec(&codec, &wire).expect("sequential fixtures should decode");
/// assert_eq!(frames.len(), 3);
/// ```
#[must_use]
pub fn sequential_fixed_header_wire(
    base_transaction_id: impl Into<TransactionId>,
    payloads: &[&[u8]],
) -> Vec<u8> {
    let first_transaction_id = base_transaction_id.into().0;
    let mut buf = Vec::new();
    for (i, payload) in payloads.iter().enumerate() {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "fixture payloads slice length will not exceed u32::MAX"
        )]
        let tid = first_transaction_id.wrapping_add(i as u32);
        buf.extend_from_slice(&valid_fixed_header_wire(payload, tid));
    }
    buf
}

// ── Deprecated names ────────────────────────────────────────────────────

/// Deprecated alias for [`valid_fixed_header_wire`].
#[deprecated(
    since = "0.4.0",
    note = "Use `valid_fixed_header_wire` instead; this name will be removed in a later breaking \
            release"
)]
#[must_use]
pub fn valid_hotline_wire(payload: &[u8], transaction_id: impl Into<TransactionId>) -> Vec<u8> {
    valid_fixed_header_wire(payload, transaction_id)
}

/// Deprecated alias for [`valid_fixed_header_frame`].
#[deprecated(
    since = "0.4.0",
    note = "Use `valid_fixed_header_frame` instead; this name will be removed in a later breaking \
            release"
)]
#[must_use]
pub fn valid_hotline_frame(
    payload: &[u8],
    transaction_id: impl Into<TransactionId>,
) -> FixedHeaderFrame {
    valid_fixed_header_frame(payload, transaction_id)
}

/// Deprecated alias for [`oversized_fixed_header_wire`].
#[deprecated(
    since = "0.4.0",
    note = "Use `oversized_fixed_header_wire` instead; this name will be removed in a later \
            breaking release"
)]
#[must_use]
pub fn oversized_hotline_wire(max_frame_length: impl Into<MaxFrameLength>) -> Vec<u8> {
    oversized_fixed_header_wire(max_frame_length)
}

/// Deprecated alias for [`truncated_fixed_header`].
#[deprecated(
    since = "0.4.0",
    note = "Use `truncated_fixed_header` instead; this name will be removed in a later breaking \
            release"
)]
#[must_use]
pub fn truncated_hotline_header() -> Vec<u8> { truncated_fixed_header() }

/// Deprecated alias for [`truncated_fixed_header_payload`].
#[deprecated(
    since = "0.4.0",
    note = "Use `truncated_fixed_header_payload` instead; this name will be removed in a later \
            breaking release"
)]
#[must_use]
pub fn truncated_hotline_payload(payload_len: impl Into<PayloadLength>) -> Vec<u8> {
    truncated_fixed_header_payload(payload_len)
}

/// Deprecated alias for [`correlated_fixed_header_wire`].
#[deprecated(
    since = "0.4.0",
    note = "Use `correlated_fixed_header_wire` instead; this name will be removed in a later \
            breaking release"
)]
#[must_use]
pub fn correlated_hotline_wire(
    transaction_id: impl Into<TransactionId>,
    payloads: &[&[u8]],
) -> Vec<u8> {
    correlated_fixed_header_wire(transaction_id, payloads)
}

/// Deprecated alias for [`sequential_fixed_header_wire`].
#[deprecated(
    since = "0.4.0",
    note = "Use `sequential_fixed_header_wire` instead; this name will be removed in a later \
            breaking release"
)]
#[must_use]
pub fn sequential_hotline_wire(
    base_transaction_id: impl Into<TransactionId>,
    payloads: &[&[u8]],
) -> Vec<u8> {
    sequential_fixed_header_wire(base_transaction_id, payloads)
}
