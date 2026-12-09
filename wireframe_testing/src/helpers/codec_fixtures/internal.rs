//! Internal helpers that construct custom fixed-header wire fixtures.

use super::TransactionId;

/// Bytes in a custom fixed-header frame header: payload length (4) + frame
/// length (4) + transaction identifier (4) + reserved (8).
pub(super) const FIXED_HEADER_LEN: usize = 20;

/// The encoded fields that form a fixed-width fixture header.
///
/// Keeping the coupled length and correlation fields together prevents a
/// fixture from accidentally combining metadata from separate frames.
#[derive(Debug, Clone, Copy)]
pub(super) struct FixedHeaderFields {
    /// The payload length the decoder must accept before reading the frame.
    pub(super) payload_len: u32,
    /// The complete frame length, including the fixed-width header.
    pub(super) frame_len: u32,
    /// The correlation value carried through the decoded frame sequence.
    pub(super) transaction_id: TransactionId,
}

/// The intentional relationship between a fixture header and its payload.
#[derive(Debug, Clone, Copy)]
pub(super) enum FrameLengthPolicy {
    /// Advertise the exact header-plus-payload length required by valid frames.
    Matching,
    /// Advertise one extra byte to exercise the decoder's size-consistency error.
    OffByOne,
}

impl FrameLengthPolicy {
    /// Calculate the declared frame length for the fixture's validation scenario.
    pub(super) fn frame_len(self, payload_len: usize) -> u32 {
        let base_len = payload_len.saturating_add(FIXED_HEADER_LEN);
        let declared_len = match self {
            Self::Matching => base_len,
            Self::OffByOne => base_len.saturating_add(1),
        };
        u32_from_usize(declared_len)
    }
}

/// A payload and the header contract it deliberately presents to the decoder.
///
/// The declared payload length is independent from `payload` so malformed
/// fixtures can exercise framing validation without exposing raw header fields
/// throughout the fixture API.
#[derive(Debug, Clone, Copy)]
pub(super) struct FixedHeaderWireFixture<'a> {
    /// The bytes placed after the header, which may differ from the declared size.
    pub(super) payload: &'a [u8],
    /// The correlation metadata encoded with this frame.
    pub(super) transaction_id: TransactionId,
    /// The payload length reported in the header for decoder validation.
    pub(super) payload_len: usize,
    /// The validity rule governing the header's frame-length field.
    pub(super) frame_length_policy: FrameLengthPolicy,
}

impl FixedHeaderWireFixture<'_> {
    /// Materialize the header while retaining the fixture's deliberate size policy.
    pub(super) fn header(&self) -> FixedHeaderFields {
        FixedHeaderFields {
            payload_len: u32_from_usize(self.payload_len),
            frame_len: self.frame_length_policy.frame_len(self.payload_len),
            transaction_id: self.transaction_id,
        }
    }
}

/// Construct a fixed-header wire frame from one payload-and-header contract.
///
/// The fixture owns every correlated field, so this helper cannot emit a
/// header whose size or correlation metadata was supplied separately.
pub(super) fn build_fixed_header_wire(fixture: FixedHeaderWireFixture<'_>) -> Vec<u8> {
    let mut buf = Vec::with_capacity(FIXED_HEADER_LEN + fixture.payload.len());
    append_fixed_header(&mut buf, fixture.header());
    buf.extend_from_slice(fixture.payload);
    buf
}

/// Bytes retained by the truncated-header fixture: enough to resemble the
/// start of a header, too few for the decoder to read one.
const TRUNCATED_HEADER_LEN: usize = 10;

/// Construct a deliberately incomplete header for the truncation fixture.
///
/// The bytes have no readable fields, so this is the one fixture that cannot
/// go through [`build_fixed_header_wire`]; it stays here so every wire sequence
/// a public fixture emits is still constructed in this module.
pub(super) fn build_truncated_fixed_header() -> Vec<u8> { vec![0; TRUNCATED_HEADER_LEN] }

/// Convert a `usize` to `u32`, saturating at `u32::MAX`.
///
/// Fixture payloads are always small enough to fit in `u32`, but we avoid a
/// truncating cast to satisfy Clippy.
pub(super) fn u32_from_usize(value: usize) -> u32 { u32::try_from(value).unwrap_or(u32::MAX) }

/// Append a fixed-width header in the format's network byte order.
///
/// The reserved bytes remain zero because the decoder treats them as opaque
/// protocol space rather than payload data.
#[expect(
    clippy::big_endian_bytes,
    reason = "fixed-header fixtures must construct the format's big-endian wire header"
)]
pub(super) fn append_fixed_header(buf: &mut Vec<u8>, header: FixedHeaderFields) {
    buf.extend_from_slice(&header.payload_len.to_be_bytes());
    buf.extend_from_slice(&header.frame_len.to_be_bytes());
    buf.extend_from_slice(&header.transaction_id.0.to_be_bytes());
    buf.extend_from_slice(&[0_u8; 8]);
}
