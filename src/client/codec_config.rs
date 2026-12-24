//! Codec configuration for wireframe clients.
//!
//! [`ClientCodecConfig`] is both the settings object for the client's default
//! length-prefixed framing and the [`FrameCodec`] that implements it, so the
//! default client goes through the same framing contract as a client built
//! with [`with_codec`](super::WireframeClientBuilder::with_codec).

use std::io;

use bytes::{Bytes, BytesMut};
use tokio_util::codec::{Decoder, Encoder, LengthDelimitedCodec};

use crate::{
    codec::{BufferState, FrameCodec, clamp_frame_length},
    frame::{Endianness, LengthFormat},
};

/// Conservative default that keeps ordinary request buffers small.
const DEFAULT_MAX_FRAME_LENGTH: usize = 1024;

/// Codec configuration for the wireframe client.
///
/// # Examples
///
/// ```
/// use wireframe::client::ClientCodecConfig;
///
/// let codec = ClientCodecConfig::default().max_frame_length(2048);
/// assert_eq!(codec.max_frame_length_value(), 2048);
/// ```
#[derive(Clone, Copy, Debug)]
pub struct ClientCodecConfig {
    /// Width and byte order of the wire length prefix.
    length_format: LengthFormat,
    /// Maximum encoded frame size enforced by both decoder and encoder.
    max_frame_length: usize,
}

impl Default for ClientCodecConfig {
    fn default() -> Self {
        Self {
            length_format: LengthFormat::default(),
            max_frame_length: DEFAULT_MAX_FRAME_LENGTH,
        }
    }
}

impl ClientCodecConfig {
    /// Set the maximum frame length for encoding and decoding.
    ///
    /// The requested value is clamped to the shared range
    /// [`MIN_FRAME_LENGTH`](crate::codec::MIN_FRAME_LENGTH)..=
    /// [`MAX_FRAME_LENGTH`](crate::codec::MAX_FRAME_LENGTH), in the same way
    /// as [`LengthDelimitedFrameCodec::new`](crate::codec::LengthDelimitedFrameCodec::new).
    /// The range bounds the configured maximum and does not impose a minimum
    /// size on individual payloads.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::client::ClientCodecConfig;
    ///
    /// let codec = ClientCodecConfig::default().max_frame_length(2048);
    /// assert_eq!(codec.max_frame_length_value(), 2048);
    /// ```
    #[must_use]
    pub fn max_frame_length(mut self, max_frame_length: usize) -> Self {
        self.max_frame_length = clamp_frame_length(max_frame_length);
        self
    }

    /// Set the length prefix format used by the codec.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::{
    ///     client::ClientCodecConfig,
    ///     frame::{Endianness, LengthFormat},
    /// };
    ///
    /// let codec = ClientCodecConfig::default().length_format(LengthFormat::u16_le());
    /// assert_eq!(codec.length_format_value().bytes(), 2);
    /// assert_eq!(codec.length_format_value().endianness(), Endianness::Little);
    /// ```
    #[must_use]
    pub const fn length_format(mut self, length_format: LengthFormat) -> Self {
        self.length_format = length_format;
        self
    }

    /// Return the configured maximum frame length.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::client::ClientCodecConfig;
    ///
    /// let codec = ClientCodecConfig::default();
    /// assert_eq!(codec.max_frame_length_value(), 1024);
    /// ```
    #[must_use]
    pub const fn max_frame_length_value(&self) -> usize { self.max_frame_length }

    /// Return the configured length prefix format.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::{client::ClientCodecConfig, frame::Endianness};
    ///
    /// let codec = ClientCodecConfig::default();
    /// assert_eq!(codec.length_format_value().bytes(), 4);
    /// assert_eq!(codec.length_format_value().endianness(), Endianness::Big);
    /// ```
    #[must_use]
    pub const fn length_format_value(&self) -> LengthFormat { self.length_format }

    /// Largest payload the configured length prefix can declare.
    ///
    /// `LengthDelimitedCodec` lowers its own limit to this value when the
    /// configured maximum exceeds it, so a two-byte prefix caps a frame at
    /// 65,535 bytes whatever `max_frame_length` says.
    fn max_declarable_length(&self) -> usize {
        u32::try_from(self.length_format.bytes().saturating_mul(8))
            .ok()
            .and_then(|bits| 1_usize.checked_shl(bits))
            .map_or(usize::MAX, |range| range - 1)
    }

    /// Build the framed transport codec with the configured wire limits.
    pub(crate) fn build_codec(&self) -> LengthDelimitedCodec {
        let mut builder = LengthDelimitedCodec::builder();
        builder.length_field_length(self.length_format.bytes());
        match self.length_format.endianness() {
            Endianness::Big => {
                builder.big_endian();
            }
            Endianness::Little => {
                builder.little_endian();
            }
        }
        builder.max_frame_length(self.max_frame_length);
        builder.new_codec()
    }

    /// Build the peek-based decoder with the configured wire limits.
    pub(crate) fn build_decoder(&self) -> ClientLengthDelimitedDecoder {
        ClientLengthDelimitedDecoder {
            inner: self.build_codec(),
            length_format: self.length_format,
            max_frame_length: self.max_frame_length,
        }
    }
}

/// Encoder half of the default client codec.
///
/// `LengthDelimitedCodec` encodes [`Bytes`], whereas the default client frame
/// is the [`BytesMut`] its decoder yields. Freezing is a pointer hand-over, so
/// this adapter adds no copy to the send path.
#[doc(hidden)]
pub struct ClientLengthDelimitedEncoder(LengthDelimitedCodec);

impl Encoder<BytesMut> for ClientLengthDelimitedEncoder {
    type Error = io::Error;

    fn encode(&mut self, item: BytesMut, dst: &mut BytesMut) -> Result<(), Self::Error> {
        self.0.encode(item.freeze(), dst)
    }
}

/// Decoder half of the default client codec.
///
/// The decoder classifies the buffered prefix before delegating to the
/// stateful [`LengthDelimitedCodec`]. An incomplete frame therefore stays in
/// the framed reader's buffer rather than being consumed into decoder state,
/// which is what lets
/// [`WireframeClient::into_transport`](super::WireframeClient::into_transport)
/// return every byte the reader had already taken from the stream.
#[doc(hidden)]
pub struct ClientLengthDelimitedDecoder {
    /// Stateful decoder used once a whole frame is buffered.
    inner: LengthDelimitedCodec,
    /// Width and byte order of the wire length prefix.
    length_format: LengthFormat,
    /// Maximum payload accepted before a frame is reported as oversized.
    max_frame_length: usize,
}

impl Decoder for ClientLengthDelimitedDecoder {
    type Item = BytesMut;
    type Error = io::Error;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        match BufferState::classify_with(src, self.length_format, self.max_frame_length) {
            BufferState::HeaderIncomplete { bytes_received } => {
                src.reserve(self.length_format.bytes() - bytes_received);
                Ok(None)
            }
            BufferState::PayloadIncomplete {
                bytes_received,
                expected,
            } => {
                src.reserve(expected - bytes_received);
                Ok(None)
            }
            // A complete frame is safe to consume. An oversized one is handed
            // to the inner decoder so its framing error survives to the caller.
            BufferState::Complete | BufferState::Oversized => self.inner.decode(src),
        }
    }
}

/// Default client framing: a configurable length prefix.
///
/// The frame type is [`BytesMut`] because that is what `LengthDelimitedCodec`
/// decodes to. Keeping it lets a received payload reach the after-receive
/// hooks, which mutate it in place, without being copied.
impl FrameCodec for ClientCodecConfig {
    type Frame = BytesMut;
    type Decoder = ClientLengthDelimitedDecoder;
    type Encoder = ClientLengthDelimitedEncoder;

    fn decoder(&self) -> Self::Decoder { self.build_decoder() }

    fn encoder(&self) -> Self::Encoder { ClientLengthDelimitedEncoder(self.build_codec()) }

    fn frame_payload(frame: &Self::Frame) -> &[u8] { frame.as_ref() }

    fn into_payload_buffer(frame: Self::Frame) -> BytesMut { frame }

    // A serialized payload is uniquely owned, so this conversion reuses its
    // allocation; a shared buffer would be copied instead.
    fn wrap_payload(&self, payload: Bytes) -> Self::Frame { BytesMut::from(payload) }

    fn max_frame_length(&self) -> usize { self.max_frame_length }

    fn max_payload_length(&self) -> usize {
        self.max_frame_length.min(self.max_declarable_length())
    }
}
