//! Configuration and outcome types for outbound streaming sends.

use std::time::Duration;

/// Configuration for outbound streaming sends.
///
/// Controls chunk sizing and timeout behaviour for
/// [`WireframeClient::send_streaming`](crate::client::WireframeClient::send_streaming)
/// and
/// [`WireframeClient::send_streaming_with_header`](crate::client::WireframeClient::send_streaming_with_header).
///
/// # Examples
///
/// ```
/// use std::time::Duration;
///
/// use wireframe::client::SendStreamingConfig;
///
/// let config = SendStreamingConfig::default()
///     .with_chunk_size(4096)
///     .with_timeout(Duration::from_secs(30));
/// ```
#[derive(Clone, Copy, Debug, Default)]
pub struct SendStreamingConfig {
    /// Optional upper bound for body bytes placed in one frame.
    chunk_size: Option<usize>,
    /// Optional deadline covering reads, writes, and flushes.
    timeout: Option<Duration>,
    /// Declared maximum length of a generated per-chunk header.
    max_header_len: usize,
}

impl SendStreamingConfig {
    /// Set the maximum number of body bytes per frame.
    ///
    /// When not set, the chunk size is derived from the codec's
    /// [`max_payload_length`](crate::codec::FrameCodec::max_payload_length)
    /// less the frame header length: the static header's own length for
    /// [`send_streaming`](crate::client::WireframeClient::send_streaming), or the
    /// declared [`max_header_len`](Self::with_max_header_len) for
    /// [`send_streaming_with_header`](crate::client::WireframeClient::send_streaming_with_header).
    ///
    /// If the configured value exceeds the available frame capacity
    /// (after accounting for the header), it is silently clamped.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::client::SendStreamingConfig;
    ///
    /// let config = SendStreamingConfig::default().with_chunk_size(8192);
    /// ```
    #[must_use]
    pub const fn with_chunk_size(mut self, size: usize) -> Self {
        self.chunk_size = Some(size);
        self
    }

    /// Set a timeout for the entire streaming send operation.
    ///
    /// If the timeout elapses, `send_streaming` returns
    /// `std::io::ErrorKind::TimedOut` and stops emitting frames.
    /// Any frames already sent remain sent.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use wireframe::client::SendStreamingConfig;
    ///
    /// let config = SendStreamingConfig::default().with_timeout(Duration::from_secs(10));
    /// ```
    #[must_use]
    pub const fn with_timeout(mut self, duration: Duration) -> Self {
        self.timeout = Some(duration);
        self
    }

    /// Declare the largest header the per-chunk callback will produce.
    ///
    /// [`send_streaming_with_header`](crate::client::WireframeClient::send_streaming_with_header)
    /// reserves this many bytes from the codec payload budget before choosing a
    /// chunk size. It must be positive, and no generated header may exceed it;
    /// a longer header is rejected before that frame is written. The static
    /// [`send_streaming`](crate::client::WireframeClient::send_streaming) form
    /// does not use this setting.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::client::SendStreamingConfig;
    ///
    /// let config = SendStreamingConfig::default().with_max_header_len(5);
    /// assert_eq!(config.max_header_len(), 5);
    /// ```
    #[must_use]
    pub const fn with_max_header_len(mut self, len: usize) -> Self {
        self.max_header_len = len;
        self
    }

    /// Return the configured chunk size, if any.
    #[must_use]
    pub const fn chunk_size(&self) -> Option<usize> { self.chunk_size }

    /// Return the configured timeout, if any.
    #[must_use]
    pub const fn timeout(&self) -> Option<Duration> { self.timeout }

    /// Return the declared maximum header length.
    #[must_use]
    pub const fn max_header_len(&self) -> usize { self.max_header_len }
}

/// Outcome of a successful streaming send operation.
///
/// Reports the number of frames emitted during the operation. Useful for
/// logging and instrumentation.
///
/// # Examples
///
/// ```
/// use wireframe::client::SendStreamingOutcome;
///
/// let outcome = SendStreamingOutcome::new(5);
/// assert_eq!(outcome.frames_sent(), 5);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SendStreamingOutcome {
    /// Number of complete frames written before the operation returned.
    frames_sent: u64,
}

impl SendStreamingOutcome {
    /// Construct an outcome with the given frame count.
    #[must_use]
    pub const fn new(frames_sent: u64) -> Self { Self { frames_sent } }

    /// Return the number of frames emitted during the operation.
    #[must_use]
    pub const fn frames_sent(&self) -> u64 { self.frames_sent }
}
