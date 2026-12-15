//! Direction and origin labels for client request hooks.
//!
//! A contextual hook can tell whether it is observing an outbound or inbound
//! frame and which client surface produced that frame. Both labels are plain
//! values so a hook can log them, store them, or match on them without
//! borrowing the context.

use std::fmt;

/// The direction in which a hooked frame travels.
///
/// # Examples
///
/// ```
/// use wireframe::client::FrameDirection;
///
/// assert_eq!(FrameDirection::Outbound.to_string(), "outbound");
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameDirection {
    /// The frame is leaving the client.
    Outbound,
    /// The frame has arrived at the client.
    Inbound,
}

impl fmt::Display for FrameDirection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Outbound => f.write_str("outbound"),
            Self::Inbound => f.write_str("inbound"),
        }
    }
}

/// The kind of frame a request hook is observing.
///
/// The origin is non-exhaustive so later client surfaces, such as the
/// codec-generic frame API planned by issue 1027, can be added without
/// breaking downstream matches.
///
/// # Examples
///
/// ```
/// use wireframe::client::{FrameDirection, FrameOrigin};
///
/// let origin = FrameOrigin::StreamChunk { index: 3 };
/// assert_eq!(origin.direction(), FrameDirection::Outbound);
/// assert_eq!(origin.to_string(), "outbound stream chunk 3 frame");
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FrameOrigin {
    /// A request serialized by `send`, `send_envelope`, or `call_streaming`.
    Request,
    /// One frame emitted by `send_streaming` or `send_streaming_with_header`.
    ///
    /// `index` is zero-based and counts frames already written in the current
    /// streaming send operation. A rejection at index zero means nothing has
    /// been sent for the operation; a rejection at a later index leaves a
    /// partially written body.
    StreamChunk {
        /// Zero-based position of the frame in the streamed body.
        index: u64,
    },
    /// A response frame read by `receive` or `receive_envelope`.
    Response,
    /// A frame read while polling a `ResponseStream`.
    StreamResponse,
}

impl FrameOrigin {
    /// Return the direction in which this frame travels.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::client::{FrameDirection, FrameOrigin};
    ///
    /// assert_eq!(FrameOrigin::Response.direction(), FrameDirection::Inbound);
    /// ```
    #[must_use]
    pub const fn direction(self) -> FrameDirection {
        match self {
            Self::Request | Self::StreamChunk { .. } => FrameDirection::Outbound,
            Self::Response | Self::StreamResponse => FrameDirection::Inbound,
        }
    }
}

impl fmt::Display for FrameOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Request => f.write_str("outbound request frame"),
            Self::StreamChunk { index } => {
                write!(f, "outbound stream chunk {index} frame")
            }
            Self::Response => f.write_str("inbound response frame"),
            Self::StreamResponse => f.write_str("inbound stream response frame"),
        }
    }
}
