//! Bounded framing contract for native protocols.
//!
//! Framing is separate from the adapter: a [`NativeDecoder`] turns buffered
//! bytes into complete inbound frames, a [`NativeEncoder`] writes outbound
//! frames, and [`FrameLimits`] states the byte caps the driver enforces. No
//! type here mentions a serializer, an envelope or a numeric route.

use std::num::NonZeroUsize;

use bytes::BytesMut;

/// Default cap applied to inbound and outbound frames when none is configured.
pub const DEFAULT_MAX_FRAME_BYTES: usize = 64 * 1024;

/// Result of one [`NativeDecoder::decode`] step.
#[non_exhaustive]
#[derive(Debug, Eq, PartialEq)]
pub enum Decoded<F> {
    /// A complete frame is available.
    Frame(F),
    /// The buffer does not yet contain a complete frame.
    NeedMoreBytes,
}

/// Byte caps the driver enforces for one connection.
///
/// Both caps are non-zero. The driver rejects an inbound buffer that would grow
/// past [`Self::inbound`] and an encoded outbound frame larger than
/// [`Self::outbound`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameLimits {
    /// Largest inbound frame the driver will buffer.
    inbound: NonZeroUsize,
    /// Largest encoded outbound frame the driver will write.
    outbound: NonZeroUsize,
}

impl FrameLimits {
    /// Build limits from non-zero inbound and outbound byte caps.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::num::NonZeroUsize;
    ///
    /// use wireframe::adapter::FrameLimits;
    ///
    /// let limits = FrameLimits::new(
    ///     NonZeroUsize::new(256).expect("non-zero"),
    ///     NonZeroUsize::new(128).expect("non-zero"),
    /// );
    /// assert_eq!(limits.inbound(), 256);
    /// assert_eq!(limits.outbound(), 128);
    /// ```
    #[must_use]
    pub const fn new(inbound: NonZeroUsize, outbound: NonZeroUsize) -> Self {
        Self { inbound, outbound }
    }

    /// Largest number of bytes buffered while decoding one inbound frame.
    #[must_use]
    pub const fn inbound(&self) -> usize { self.inbound.get() }

    /// Largest number of bytes one encoded outbound frame may occupy.
    #[must_use]
    pub const fn outbound(&self) -> usize { self.outbound.get() }
}

impl Default for FrameLimits {
    fn default() -> Self {
        // Both defaults are non-zero compile-time constants.
        const CAP: Option<NonZeroUsize> = NonZeroUsize::new(DEFAULT_MAX_FRAME_BYTES);
        Self {
            inbound: CAP.unwrap_or(NonZeroUsize::MIN),
            outbound: CAP.unwrap_or(NonZeroUsize::MIN),
        }
    }
}

/// Decodes bounded inbound bytes into complete native frames.
///
/// A decoder is called with the driver-owned buffer and may retain incomplete
/// bytes in its own state. Bytes it consumes count toward the inbound byte cap
/// of the frame in progress, so an incremental decoder cannot exceed the cap;
/// ending the stream with a frame in progress is malformed input even when the
/// driver-owned buffer is empty. Every error is treated as malformed input;
/// transport errors arise only from the driver's own reads and writes.
///
/// When returning a frame, the decoder is responsible for the bytes of that
/// frame alone. Any bytes past the frame must stay in `src`, because the driver
/// resets the frame-in-progress count when it receives a frame and cannot see
/// bytes the decoder holds for a later frame.
pub trait NativeDecoder: Send {
    /// Complete inbound frame type.
    type Frame;

    /// Error reported when the buffered bytes are malformed.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Consume as many bytes as form one frame, or report that more are needed.
    ///
    /// # Errors
    ///
    /// Returns `Self::Error` when the buffer cannot form a valid frame.
    fn decode(&mut self, src: &mut BytesMut) -> Result<Decoded<Self::Frame>, Self::Error>;
}

/// Encodes one outbound native frame into the driver-owned buffer.
pub trait NativeEncoder: Send {
    /// Outbound frame type.
    type Frame;

    /// Error reported when the frame cannot be encoded.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Append `frame` to `dst`.
    ///
    /// # Errors
    ///
    /// Returns `Self::Error` when the frame cannot be represented.
    fn encode(&mut self, frame: Self::Frame, dst: &mut BytesMut) -> Result<(), Self::Error>;
}

/// Factory for per-connection decoder and encoder values and their byte caps.
pub trait NativeFraming: Send + Sync + 'static {
    /// Complete inbound frame type.
    type Inbound: Send + 'static;

    /// Outbound frame type.
    type Outbound: Send + 'static;

    /// Decoder built for each connection.
    type Decoder: NativeDecoder<Frame = Self::Inbound> + Send;

    /// Encoder built for each connection.
    type Encoder: NativeEncoder<Frame = Self::Outbound> + Send;

    /// Build a fresh decoder for one connection.
    #[must_use]
    fn decoder(&self) -> Self::Decoder;

    /// Build a fresh encoder for one connection.
    #[must_use]
    fn encoder(&self) -> Self::Encoder;

    /// Return the byte caps the driver enforces.
    #[must_use]
    fn limits(&self) -> FrameLimits;
}
