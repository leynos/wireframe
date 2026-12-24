//! Pluggable framing codecs for wire protocols.
//!
//! Codecs define how raw byte streams are split into frames and how outgoing
//! payloads are wrapped for transmission. The default implementation uses a
//! length-prefixed format compatible with the previous Wireframe behaviour.
//!
//! # Error Handling
//!
//! The codec layer provides a structured error taxonomy via [`CodecError`] that
//! distinguishes between framing errors, protocol errors, I/O errors, and EOF
//! conditions. See the [`error`] module for details.
//!
//! Recovery policies determine how errors are handled:
//!
//! - [`RecoveryPolicy::Drop`]: Discard the malformed frame and continue.
//! - [`RecoveryPolicy::Quarantine`]: Pause the connection temporarily.
//! - [`RecoveryPolicy::Disconnect`]: Terminate the connection.
//!
//! See the [`recovery`] module for customizing error handling behaviour.

use std::io;

use bytes::{Bytes, BytesMut};
use tokio_util::codec::{Decoder, Encoder};

// The combined adapter serves the client runtime and the server's test-only
// driver. The client runtime is compiled out under `cfg(loom)`, and the driver
// exists only in test builds, so a Loom dependency build has no user for the
// module. Keep it in test builds, where the driver is still compiled.
#[cfg(any(test, not(loom)))]
pub(crate) mod combined;
pub mod error;
mod length_delimited;
pub mod recovery;

pub use error::{CodecError, EofError, FramingError, ProtocolError};
// Only the client runtime classifies buffers with a configurable prefix, and
// that runtime is compiled out under `cfg(loom)`.
#[cfg(not(loom))]
pub(crate) use length_delimited::BufferState;
pub(crate) use length_delimited::eof_condition;
pub use length_delimited::{
    LENGTH_HEADER_SIZE,
    LengthDelimitedDecoder,
    LengthDelimitedEncoder,
    LengthDelimitedFrameCodec,
};
pub use recovery::{
    CodecErrorContext,
    DefaultRecoveryPolicy,
    RecoveryConfig,
    RecoveryPolicy,
    RecoveryPolicyHook,
};

/// Smallest maximum frame length accepted by the built-in client and server
/// codecs.
///
/// Requested maxima passed to the built-in client configuration and the
/// length-delimited server codec constructor are clamped to at least this
/// value. This is a floor for the configured maximum, not a minimum payload
/// size: individual payloads may be shorter. Custom [`FrameCodec`]
/// implementations define their own limits.
pub const MIN_FRAME_LENGTH: usize = 64;

/// Largest maximum frame length accepted by the built-in client and server
/// codecs (16 MiB).
///
/// Requested maxima passed to the built-in client configuration and the
/// length-delimited server codec constructor are clamped to at most this
/// value to prevent unbounded memory allocation. Custom [`FrameCodec`]
/// implementations define their own limits.
pub const MAX_FRAME_LENGTH: usize = 16 * 1024 * 1024;

/// Clamp a requested maximum frame length to the shared supported range.
///
/// The inclusive range is [`MIN_FRAME_LENGTH`]..=[`MAX_FRAME_LENGTH`]. This
/// legacy compatibility policy is used by the built-in client and server
/// codec constructors and clamps the configured maximum; it does not impose a
/// minimum size on individual payloads. RFC 0007 proposes fallible
/// resource-policy construction that rejects an invalid limit instead of
/// clamping it, which is a separate future requirement.
pub(crate) fn clamp_frame_length(value: usize) -> usize {
    value.clamp(MIN_FRAME_LENGTH, MAX_FRAME_LENGTH)
}

#[doc(hidden)]
pub mod examples;

/// Trait for pluggable frame codecs supporting different wire protocols.
///
/// Implementors define their own `Frame` type (for example, a struct carrying
/// transaction identifiers) and provide decoder/encoder instances.
pub trait FrameCodec: Send + Sync + Clone + 'static {
    /// Frame type produced by decoding.
    type Frame: Send + Sync + 'static;
    /// Decoder type for this codec.
    type Decoder: Decoder<Item = Self::Frame, Error = io::Error> + Send;
    /// Encoder type for this codec.
    type Encoder: Encoder<Self::Frame, Error = io::Error> + Send;

    /// Create a Tokio decoder for this codec.
    fn decoder(&self) -> Self::Decoder;

    /// Create a Tokio encoder for this codec.
    fn encoder(&self) -> Self::Encoder;

    /// Extract the message payload bytes from a frame.
    fn frame_payload(frame: &Self::Frame) -> &[u8];

    /// Extract the message payload bytes from a frame as owned [`Bytes`].
    ///
    /// This method enables zero-copy payload extraction for codecs whose frame
    /// type uses `Bytes` internally. The default implementation copies the
    /// slice returned by [`frame_payload`][Self::frame_payload] into a new
    /// `Bytes` buffer.
    ///
    /// Override this method when the frame type can provide the payload
    /// without allocation.
    fn frame_payload_bytes(frame: &Self::Frame) -> Bytes {
        Bytes::copy_from_slice(Self::frame_payload(frame))
    }

    /// Consume a frame and return its payload as a mutable buffer.
    ///
    /// [`WireframeClient`](crate::client::WireframeClient) calls this for each
    /// received frame, because its after-receive hooks may rewrite the payload
    /// in place before it is deserialized. The default implementation copies
    /// the slice returned by [`frame_payload`][Self::frame_payload].
    ///
    /// Override this method when the frame owns its payload and can hand it
    /// over without copying.
    ///
    /// # Examples
    ///
    /// ```
    /// use bytes::Bytes;
    /// use wireframe::codec::{FrameCodec, LengthDelimitedFrameCodec};
    ///
    /// let codec = LengthDelimitedFrameCodec::new(64);
    /// let frame = codec.wrap_payload(Bytes::from_static(b"ping"));
    /// let mut payload = LengthDelimitedFrameCodec::into_payload_buffer(frame);
    /// payload.extend_from_slice(b"!");
    /// assert_eq!(payload.as_ref(), b"ping!");
    /// ```
    fn into_payload_buffer(frame: Self::Frame) -> BytesMut {
        BytesMut::from(Self::frame_payload(&frame))
    }

    /// Wrap serialized payload bytes into a frame for sending.
    fn wrap_payload(&self, payload: Bytes) -> Self::Frame;

    /// Extract correlation ID for request/response matching.
    ///
    /// Returns `None` for protocols without correlation (for example, RESP).
    fn correlation_id(_frame: &Self::Frame) -> Option<u64> { None }

    /// Maximum frame length this codec will accept.
    fn max_frame_length(&self) -> usize;

    /// Largest payload [`wrap_payload`][Self::wrap_payload] can take while the
    /// encoder still accepts the resulting frame.
    ///
    /// Callers that choose a payload size themselves, such as the client's
    /// [`send_streaming`](crate::client::WireframeClient::send_streaming),
    /// budget against this value. The default returns
    /// [`max_frame_length`][Self::max_frame_length], which is correct only
    /// when the encoder accepts a payload of that full length.
    ///
    /// Override this method when the encoder accepts less than that:
    ///
    /// - it counts bytes the codec adds (a tag, a sequence number, an in-band header) against its
    ///   limit, so return the limit less those bytes; or
    /// - the wire format's length field cannot declare a payload as large as the configured limit,
    ///   so return the smaller of the two.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::codec::{FrameCodec, LengthDelimitedFrameCodec};
    ///
    /// let codec = LengthDelimitedFrameCodec::new(128);
    /// assert_eq!(codec.max_payload_length(), 128);
    /// ```
    fn max_payload_length(&self) -> usize { self.max_frame_length() }
}

#[cfg(test)]
mod tests;
