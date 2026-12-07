//! Custom fixed-header frame codec shared by tests and examples.
//!
//! The format is a 20-byte big-endian header followed by the payload. The
//! header declares the payload length, the frame length (header plus payload),
//! a transaction identifier and eight reserved bytes. It is not the Hotline
//! protocol header: field order, field meaning and the definition of the size
//! words differ, so the two formats are not interoperable and Hotline bytes
//! can be misinterpreted.

use std::io;

use bytes::{Buf, BufMut, Bytes, BytesMut};
use tokio_util::codec::{Decoder, Encoder};

use super::framing::{FrameExtent, FrameLayout, decode_one, finish_decoding};
use crate::codec::FrameCodec;

/// Bytes in a custom fixed-header frame header.
const FIXED_HEADER_LEN: usize = 20;
/// Largest payload whose whole frame, header included, a fixed header's `u32`
/// frame-length field can declare.
const FIXED_HEADER_MAX_PAYLOAD_LEN: usize = (u32::MAX as usize).saturating_sub(FIXED_HEADER_LEN);

/// A frame with a custom 20-byte big-endian fixed header.
///
/// The header carries the payload length, the frame length (header plus
/// payload), a transaction identifier and eight reserved bytes. This is not
/// the Hotline protocol header; see [`FixedHeaderFrameCodec`].
#[derive(Clone, Debug)]
pub struct FixedHeaderFrame {
    /// Transaction identifier from the fixed header.
    pub transaction_id: u32,
    /// Frame payload following the fixed header.
    pub payload: Bytes,
}

/// Codec for the custom 20-byte fixed-header frame format.
///
/// The header is, in network byte order:
///
/// | Offset | Size | Field                                  |
/// | ------ | ---- | -------------------------------------- |
/// | 0      | 4    | payload length                         |
/// | 4      | 4    | frame length: header plus payload      |
/// | 8      | 4    | transaction identifier                 |
/// | 12     | 8    | reserved: written zero, ignored on read |
///
/// `max_frame_length` limits payload bytes, not total frame bytes: the fixed
/// header adds 20 bytes beyond that limit. A payload length the header's `u32`
/// frame-length field cannot represent is rejected as `payload too large`
/// before the size-consistency check, which also keeps the length arithmetic
/// overflow-free on 32-bit targets. The format is not the Hotline protocol
/// header; the two formats are not interoperable, and Hotline bytes can be
/// misinterpreted.
#[derive(Clone, Debug)]
pub struct FixedHeaderFrameCodec {
    max_frame_length: usize,
}

impl FixedHeaderFrameCodec {
    /// Construct a fixed-header codec with a maximum payload length.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::codec::{FrameCodec, examples::FixedHeaderFrameCodec};
    ///
    /// let codec = FixedHeaderFrameCodec::new(1024);
    ///
    /// assert_eq!(codec.max_frame_length(), 1024);
    /// ```
    #[must_use]
    pub const fn new(max_frame_length: usize) -> Self { Self { max_frame_length } }
}

/// Fields a fixed header supplies once the whole header is buffered.
#[derive(Clone, Copy, Debug)]
pub(super) struct FixedHeaderFields {
    /// Declared payload length.
    payload_len: usize,
    /// Declared length of the header and payload together.
    frame_len: usize,
    /// Transaction identifier from the header.
    transaction_id: u32,
}

/// Adapter that encodes and decodes custom fixed-header frames.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct FixedHeaderAdapter {
    max_frame_length: usize,
}

impl FixedHeaderAdapter {
    const fn new(max_frame_length: usize) -> Self { Self { max_frame_length } }

    /// Take one validated frame off the front of the buffer.
    fn take_frame(src: &mut BytesMut, header: FixedHeaderFields) -> FixedHeaderFrame {
        let mut frame_bytes = src.split_to(header.frame_len);
        frame_bytes.advance(FIXED_HEADER_LEN);
        FixedHeaderFrame {
            transaction_id: header.transaction_id,
            payload: frame_bytes.freeze(),
        }
    }
}

impl FrameLayout for FixedHeaderAdapter {
    type Header = FixedHeaderFields;
    const HEADER_LEN: usize = FIXED_HEADER_LEN;

    fn parse_header(&self, src: &[u8]) -> io::Result<FixedHeaderFields> {
        let mut header = src;
        let payload_len = header.get_u32() as usize;
        let frame_len = header.get_u32() as usize;
        let transaction_id = header.get_u32();
        if payload_len > self.max_frame_length {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "payload too large",
            ));
        }
        // The frame-length field cannot represent a larger payload plus the
        // header. Checking before the addition also keeps it overflow-free on
        // 32-bit targets when the configured limit is `usize::MAX`.
        if payload_len > FIXED_HEADER_MAX_PAYLOAD_LEN {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "payload too large",
            ));
        }
        if frame_len != payload_len + FIXED_HEADER_LEN {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid total size",
            ));
        }
        Ok(FixedHeaderFields {
            payload_len,
            frame_len,
            transaction_id,
        })
    }

    fn extent(header: &FixedHeaderFields) -> FrameExtent {
        FrameExtent::new(FIXED_HEADER_LEN, header.payload_len)
    }
}

impl Decoder for FixedHeaderAdapter {
    type Item = FixedHeaderFrame;
    type Error = io::Error;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        decode_one(self, src, Self::take_frame)
    }

    /// Classify an incomplete buffer now that the peer has closed.
    ///
    /// A malformed header still reports its framing error rather than a
    /// truncation, and the buffer is never consumed, so the connection can pass
    /// every received byte to the `on_eof` hook.
    fn decode_eof(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        let extent = self.buffered_extent(src)?;
        finish_decoding::<Self, _>(src, extent, |buffer| self.decode(buffer))
    }
}

impl Encoder<FixedHeaderFrame> for FixedHeaderAdapter {
    type Error = io::Error;

    fn encode(&mut self, item: FixedHeaderFrame, dst: &mut BytesMut) -> Result<(), Self::Error> {
        let payload_size = item.payload.len();
        if payload_size > self.max_frame_length {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "payload too large",
            ));
        }
        let frame_size = payload_size + FIXED_HEADER_LEN;
        let wire_payload_size = u32::try_from(payload_size)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "payload too large"))?;
        let wire_frame_size = u32::try_from(frame_size)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "payload too large"))?;
        dst.reserve(wire_frame_size as usize);
        dst.put_u32(wire_payload_size);
        dst.put_u32(wire_frame_size);
        dst.put_u32(item.transaction_id);
        dst.put_bytes(0, 8);
        // The payload is copied into the transport buffer; record it so the
        // copied-byte baseline is comparable across codecs.
        crate::benchmark_counters::record_framed(payload_size);
        dst.extend_from_slice(&item.payload);
        Ok(())
    }
}

impl FrameCodec for FixedHeaderFrameCodec {
    type Frame = FixedHeaderFrame;
    type Decoder = FixedHeaderAdapter;
    type Encoder = FixedHeaderAdapter;

    fn decoder(&self) -> Self::Decoder { FixedHeaderAdapter::new(self.max_frame_length) }

    fn encoder(&self) -> Self::Encoder { FixedHeaderAdapter::new(self.max_frame_length) }

    fn frame_payload(frame: &Self::Frame) -> &[u8] { &frame.payload }

    fn frame_payload_bytes(frame: &Self::Frame) -> Bytes { frame.payload.clone() }

    fn wrap_payload(&self, payload: Bytes) -> Self::Frame {
        FixedHeaderFrame {
            transaction_id: 0,
            payload,
        }
    }

    fn correlation_id(frame: &Self::Frame) -> Option<u64> { Some(u64::from(frame.transaction_id)) }

    fn max_frame_length(&self) -> usize { self.max_frame_length }

    // The header declares the whole frame's size in a `u32`, which bounds a
    // payload even when the configured limit is larger.
    fn max_payload_length(&self) -> usize {
        self.max_frame_length.min(FIXED_HEADER_MAX_PAYLOAD_LEN)
    }
}
