//! Default length-prefixed frame codec.
//!
//! [`LengthDelimitedFrameCodec`] frames payloads behind a four-byte big-endian
//! length prefix. Its decoder is peek-based so a truncated frame is reported
//! as a structured EOF condition instead of being silently consumed.

use std::io;

use bytes::{Buf, Bytes, BytesMut};
use tokio_util::codec::{Decoder, Encoder, LengthDelimitedCodec, LengthDelimitedCodecError};

use super::{CodecError, EofError, FrameCodec, FramingError, clamp_frame_length};
use crate::frame::{Endianness, LengthFormat};

/// Default codec using `tokio_util`'s `LengthDelimitedCodec`.
///
/// Provides backward compatibility with existing wireframe users. Uses a
/// 4-byte big-endian length prefix (`tokio_util` default).
#[derive(Clone, Debug)]
pub struct LengthDelimitedFrameCodec {
    /// Maximum payload accepted before the encoder reports a framing error.
    max_frame_length: usize,
}

impl LengthDelimitedFrameCodec {
    /// Construct a new codec with a maximum frame length.
    ///
    /// The requested maximum is clamped to the shared inclusive range
    /// [`MIN_FRAME_LENGTH`](crate::codec::MIN_FRAME_LENGTH)..=
    /// [`MAX_FRAME_LENGTH`](crate::codec::MAX_FRAME_LENGTH). The range bounds
    /// the configured maximum and does not impose a minimum size on individual
    /// payloads.
    ///
    /// This legacy compatibility policy clamps the requested maximum. RFC 0007
    /// proposes fallible resource-policy construction that rejects an invalid
    /// limit instead of clamping it; that future requirement is separate from
    /// this compatibility behaviour.
    #[must_use]
    pub fn new(max_frame_length: usize) -> Self {
        Self {
            max_frame_length: clamp_frame_length(max_frame_length),
        }
    }

    /// Return the maximum frame length accepted by this codec.
    #[must_use]
    pub const fn max_frame_length(&self) -> usize { self.max_frame_length }

    /// Build a fresh tokio codec so encoder and decoder state remain isolated.
    fn new_inner_codec(&self) -> LengthDelimitedCodec {
        LengthDelimitedCodec::builder()
            .max_frame_length(self.max_frame_length)
            .new_codec()
    }
}

impl Default for LengthDelimitedFrameCodec {
    fn default() -> Self {
        Self {
            max_frame_length: 1024,
        }
    }
}

/// Length prefix header size (4 bytes for big-endian u32).
pub const LENGTH_HEADER_SIZE: usize = 4;

/// Decoder half of [`LengthDelimitedFrameCodec`].
///
/// The decoder is deliberately peek-based: an incomplete frame stays in the
/// read buffer untouched, so the connection loop can report the exact bytes
/// that were received when the peer disconnects. Only a buffer holding a
/// complete frame, or one whose declared length exceeds the configured
/// maximum, is handed to the inner decoder.
///
/// A truncated frame is reported as [`CodecError::Eof`] carrying
/// [`EofError::MidHeader`] or [`EofError::MidFrame`], which is the signal a
/// connection uses to run the protocol `on_eof` hook.
#[doc(hidden)]
pub struct LengthDelimitedDecoder {
    /// Stateful length-delimited decoder used for one stream.
    inner: LengthDelimitedCodec,
    /// Maximum payload length, mirrored here to classify a buffer without
    /// decoding it.
    max_frame_length: usize,
}

impl Decoder for LengthDelimitedDecoder {
    type Item = Bytes;
    type Error = io::Error;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        match BufferState::classify(src, self.max_frame_length) {
            BufferState::HeaderIncomplete { bytes_received } => {
                src.reserve(LENGTH_HEADER_SIZE - bytes_received);
                Ok(None)
            }
            BufferState::PayloadIncomplete {
                bytes_received,
                expected,
            } => {
                src.reserve(expected - bytes_received);
                Ok(None)
            }
            // A complete frame is available, or the declared length is too
            // large. Delegating the oversized case preserves the framing error
            // and its `Drop` recovery policy instead of reporting truncation.
            BufferState::Complete | BufferState::Oversized => self
                .inner
                .decode(src)
                .map(|opt| opt.map(BytesMut::freeze))
                .map_err(|error| as_framing_error(error, src, self.max_frame_length)),
        }
    }

    fn decode_eof(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        match BufferState::classify(src, self.max_frame_length) {
            // Clean close: no data remains at a frame boundary.
            BufferState::HeaderIncomplete { bytes_received: 0 } => Ok(None),
            BufferState::HeaderIncomplete { bytes_received } => {
                Err(CodecError::Eof(EofError::MidHeader {
                    bytes_received,
                    header_size: LENGTH_HEADER_SIZE,
                })
                .into())
            }
            BufferState::PayloadIncomplete {
                bytes_received,
                expected,
            } => Err(CodecError::Eof(EofError::MidFrame {
                bytes_received,
                expected,
            })
            .into()),
            // Only a complete frame is decoded here, so the inner decoder
            // never has to guess why its input ended. An oversized frame is
            // still delegated, so its framing error survives to the caller.
            BufferState::Complete | BufferState::Oversized => self
                .inner
                .decode_eof(src)
                .map(|opt| opt.map(BytesMut::freeze))
                .map_err(|error| as_framing_error(error, src, self.max_frame_length)),
        }
    }
}

/// How much of the next frame the read buffer holds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BufferState {
    /// Fewer than [`LENGTH_HEADER_SIZE`] bytes are buffered.
    HeaderIncomplete {
        /// Header bytes received so far.
        bytes_received: usize,
    },
    /// The header is complete but the declared payload is not.
    PayloadIncomplete {
        /// Payload bytes received so far.
        bytes_received: usize,
        /// Payload length the header declares.
        expected: usize,
    },
    /// A complete frame is buffered.
    Complete,
    /// The declared payload exceeds the configured maximum.
    Oversized,
}

impl BufferState {
    /// Classify `src` against the default four-byte big-endian prefix.
    fn classify(src: &[u8], max_frame_length: usize) -> Self {
        Self::classify_with(src, LengthFormat::u32_be(), max_frame_length)
    }

    /// Classify `src` against `format` without consuming any of it.
    ///
    /// A caller that decodes only [`Complete`](Self::Complete) or
    /// [`Oversized`](Self::Oversized) buffers never consumes a partial frame,
    /// so those bytes remain available to whoever takes over the stream.
    pub(crate) fn classify_with(src: &[u8], format: LengthFormat, max_frame_length: usize) -> Self {
        let header_len = format.bytes();
        if src.len() < header_len {
            return Self::HeaderIncomplete {
                bytes_received: src.len(),
            };
        }
        let Some(declared) = declared_payload_length_with(src, format) else {
            // The header slice is present, so this is unreachable in practice;
            // treat it as an incomplete header rather than guessing.
            return Self::HeaderIncomplete {
                bytes_received: src.len(),
            };
        };
        if declared > max_frame_length {
            return Self::Oversized;
        }
        let received = src.len() - header_len;
        if received < declared {
            return Self::PayloadIncomplete {
                bytes_received: received,
                expected: declared,
            };
        }
        Self::Complete
    }
}

/// Read the default big-endian length prefix without consuming it.
fn declared_payload_length(src: &[u8]) -> Option<usize> {
    declared_payload_length_with(src, LengthFormat::u32_be())
}

/// Read a length prefix in `format` without consuming it.
///
/// The prefix is widened into a `u64`, so a platform with a 32-bit `usize`
/// saturates at [`usize::MAX`] and reports the frame as oversized instead of
/// truncating it.
fn declared_payload_length_with(src: &[u8], format: LengthFormat) -> Option<usize> {
    // A format is at most eight bytes wide and the header slice was taken with
    // that width, so `get_uint` cannot exhaust the buffer or exceed `u64`.
    let header = src.get(..format.bytes())?;
    let mut wire_bytes = header;
    let value = match format.endianness() {
        Endianness::Big => wire_bytes.get_uint(header.len()),
        Endianness::Little => wire_bytes.get_uint_le(header.len()),
    };
    Some(usize::try_from(value).unwrap_or(usize::MAX))
}

/// Reclassify `tokio_util`'s oversize error as a structured framing error.
///
/// The inner codec reports a length prefix beyond `max` as an [`io::Error`] of
/// kind `InvalidData` whose source is [`LengthDelimitedCodecError`]. Reported
/// unchanged, the recovery coordinator would present it to a
/// [`RecoveryPolicyHook`] as [`CodecError::Io`] and record `error_type="io"`,
/// so an operator could not tell a framing failure apart from a transport
/// failure.
///
/// The declared length is still in `src` because the inner decoder returns
/// before it consumes the header. If it cannot be read, the error is passed
/// through untouched rather than reporting a size that was never observed.
fn as_framing_error(error: io::Error, src: &BytesMut, max: usize) -> io::Error {
    let is_oversize = error.kind() == io::ErrorKind::InvalidData
        && error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<LengthDelimitedCodecError>())
            .is_some();
    if !is_oversize {
        return error;
    }

    declared_payload_length(src).map_or(error, |size| {
        CodecError::Framing(FramingError::OversizedFrame { size, max }).into()
    })
}

/// Recover the structured EOF condition from a decoder's I/O error.
///
/// The default [`LengthDelimitedDecoder`] reports truncation as
/// [`CodecError::Eof`]. A custom decoder opts in to `on_eof` dispatch by
/// returning the same error from its `decode_eof` implementation.
pub(crate) fn eof_condition(error: &io::Error) -> Option<EofError> {
    error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<CodecError>())
        .and_then(|codec_error| match codec_error {
            CodecError::Eof(eof) => Some(*eof),
            _ => None,
        })
}

/// Encoder half of [`LengthDelimitedFrameCodec`].
#[doc(hidden)]
pub struct LengthDelimitedEncoder {
    /// Stateful length-delimited encoder used for one stream.
    inner: LengthDelimitedCodec,
    /// Local limit checked before delegating to the underlying encoder.
    max_frame_length: usize,
}

impl Encoder<Bytes> for LengthDelimitedEncoder {
    type Error = io::Error;

    fn encode(&mut self, item: Bytes, dst: &mut BytesMut) -> Result<(), Self::Error> {
        if item.len() > self.max_frame_length {
            return Err(CodecError::Framing(FramingError::OversizedFrame {
                size: item.len(),
                max: self.max_frame_length,
            })
            .into());
        }
        // `tokio_util` copies the payload into `dst`; the counter records that
        // copy so a byte-level baseline can report it even though the
        // allocation count does not change.
        crate::benchmark_counters::record_framed(item.len());
        self.inner.encode(item, dst)
    }
}

impl FrameCodec for LengthDelimitedFrameCodec {
    type Frame = Bytes;
    type Decoder = LengthDelimitedDecoder;
    type Encoder = LengthDelimitedEncoder;

    fn decoder(&self) -> Self::Decoder {
        LengthDelimitedDecoder {
            inner: self.new_inner_codec(),
            max_frame_length: self.max_frame_length,
        }
    }

    fn encoder(&self) -> Self::Encoder {
        LengthDelimitedEncoder {
            inner: self.new_inner_codec(),
            max_frame_length: self.max_frame_length,
        }
    }

    fn frame_payload(frame: &Self::Frame) -> &[u8] { frame.as_ref() }

    fn frame_payload_bytes(frame: &Self::Frame) -> Bytes { frame.clone() }

    // `Bytes` converts in place when it is the sole owner of its storage and
    // copies otherwise, so this is never worse than the default.
    fn into_payload_buffer(frame: Self::Frame) -> BytesMut { BytesMut::from(frame) }

    fn wrap_payload(&self, payload: Bytes) -> Self::Frame { payload }

    fn max_frame_length(&self) -> usize { self.max_frame_length }
}
