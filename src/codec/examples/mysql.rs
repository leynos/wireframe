//! `MySQL` classic packet-header frame codec shared by tests and examples.
//!
//! The codec implements only the 4-byte classic packet header: a three-byte
//! little-endian payload length and a one-byte sequence number. It does not
//! reassemble continuation packets or empty terminator packets, does not track
//! sequence numbers, and applies a configured payload limit.

use std::io;

use bytes::{Buf, BufMut, Bytes, BytesMut};
use tokio_util::codec::{Decoder, Encoder};

use super::framing::{FrameExtent, FrameLayout, decode_one, finish_decoding};
use crate::codec::FrameCodec;

/// Bytes in a `MySQL` frame header.
const MYSQL_HEADER_LEN: usize = 4;
/// Largest payload a `MySQL` header's three-byte length field can declare.
const MYSQL_MAX_PAYLOAD_LEN: usize = 0xff_ff_ff;

/// A `MySQL` frame with a 3-byte little-endian length and sequence number.
#[derive(Clone, Debug)]
pub struct MysqlFrame {
    /// Sequence number from the `MySQL` frame header.
    pub sequence_id: u8,
    /// Frame payload following the `MySQL` header.
    pub payload: Bytes,
}

/// Codec for `MySQL` classic packet headers.
///
/// Only the 4-byte packet header is implemented: a three-byte little-endian
/// payload length and a sequence byte. The codec does not reassemble
/// continuation packets or empty terminator packets, does not track sequence
/// numbers, and limits payloads to `max_frame_length`.
#[derive(Clone, Debug)]
pub struct MysqlFrameCodec {
    max_frame_length: usize,
}

impl MysqlFrameCodec {
    /// Construct a `MySQL` codec with a maximum frame length.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::codec::{FrameCodec, examples::MysqlFrameCodec};
    ///
    /// let codec = MysqlFrameCodec::new(1024);
    ///
    /// assert_eq!(codec.max_frame_length(), 1024);
    /// ```
    #[must_use]
    pub const fn new(max_frame_length: usize) -> Self { Self { max_frame_length } }
}

/// Adapter that encodes and decodes `MySQL` frames.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct MysqlAdapter {
    max_frame_length: usize,
}

/// Fields a `MySQL` header supplies once the whole header is buffered.
#[derive(Clone, Copy, Debug)]
pub(super) struct MysqlHeader {
    /// Declared payload length.
    payload_len: usize,
    /// Sequence number from the header.
    sequence_id: u8,
}

impl MysqlAdapter {
    const fn new(max_frame_length: usize) -> Self { Self { max_frame_length } }

    /// Take one validated frame off the front of the buffer.
    fn take_frame(src: &mut BytesMut, header: MysqlHeader) -> MysqlFrame {
        let mut frame_bytes = src.split_to(MYSQL_HEADER_LEN + header.payload_len);
        frame_bytes.advance(MYSQL_HEADER_LEN);
        MysqlFrame {
            sequence_id: header.sequence_id,
            payload: frame_bytes.freeze(),
        }
    }
}

impl FrameLayout for MysqlAdapter {
    type Header = MysqlHeader;
    const HEADER_LEN: usize = MYSQL_HEADER_LEN;

    fn parse_header(&self, src: &[u8]) -> io::Result<MysqlHeader> {
        let mut header = src;
        let payload_len = (header.get_u8() as usize)
            | ((header.get_u8() as usize) << 8)
            | ((header.get_u8() as usize) << 16);
        let sequence_id = header.get_u8();
        if payload_len > self.max_frame_length {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "payload too large",
            ));
        }
        Ok(MysqlHeader {
            payload_len,
            sequence_id,
        })
    }

    fn extent(header: &MysqlHeader) -> FrameExtent {
        FrameExtent::new(MYSQL_HEADER_LEN, header.payload_len)
    }
}

impl Decoder for MysqlAdapter {
    type Item = MysqlFrame;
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

impl Encoder<MysqlFrame> for MysqlAdapter {
    type Error = io::Error;

    fn encode(&mut self, item: MysqlFrame, dst: &mut BytesMut) -> Result<(), Self::Error> {
        let payload_len = item.payload.len();
        if payload_len > self.max_frame_length {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "payload too large",
            ));
        }
        if payload_len > MYSQL_MAX_PAYLOAD_LEN {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "payload too long",
            ));
        }

        let payload_len_u32 = u32::try_from(payload_len)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "payload too long"))?;
        let len_lo = (payload_len_u32 & 0xff) as u8;
        let len_mid = ((payload_len_u32 >> 8) & 0xff) as u8;
        let len_hi = ((payload_len_u32 >> 16) & 0xff) as u8;

        dst.reserve(MYSQL_HEADER_LEN + payload_len);
        dst.put_u8(len_lo);
        dst.put_u8(len_mid);
        dst.put_u8(len_hi);
        dst.put_u8(item.sequence_id);
        dst.extend_from_slice(&item.payload);
        Ok(())
    }
}

impl FrameCodec for MysqlFrameCodec {
    type Frame = MysqlFrame;
    type Decoder = MysqlAdapter;
    type Encoder = MysqlAdapter;

    fn decoder(&self) -> Self::Decoder { MysqlAdapter::new(self.max_frame_length) }

    fn encoder(&self) -> Self::Encoder { MysqlAdapter::new(self.max_frame_length) }

    fn frame_payload(frame: &Self::Frame) -> &[u8] { &frame.payload }

    fn frame_payload_bytes(frame: &Self::Frame) -> Bytes { frame.payload.clone() }

    fn wrap_payload(&self, payload: Bytes) -> Self::Frame {
        MysqlFrame {
            sequence_id: 0,
            payload,
        }
    }

    // MySQL sequence_id is a packet counter, not a true correlation ID.
    fn correlation_id(frame: &Self::Frame) -> Option<u64> { Some(u64::from(frame.sequence_id)) }

    fn max_frame_length(&self) -> usize { self.max_frame_length }

    // The three-byte length field bounds a payload even when the configured
    // limit is larger.
    fn max_payload_length(&self) -> usize { self.max_frame_length.min(MYSQL_MAX_PAYLOAD_LEN) }
}
