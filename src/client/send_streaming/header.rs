//! Per-chunk header generation for outbound streaming sends.

use tokio::io::AsyncRead;

use super::{
    SendStreamingConfig,
    SendStreamingOutcome,
    core::{StreamingPlan, dynamic_chunk_size},
};
use crate::{
    client::{ClientError, runtime::ClientStream},
    codec::FrameCodec,
    serializer::Serializer,
};

/// Metadata describing one outbound stream chunk.
///
/// The header generator installed with
/// [`WireframeClient::send_streaming_with_header`](crate::client::WireframeClient::send_streaming_with_header) receives this value once per
/// emitted chunk and returns the protocol header bytes for that frame. The
/// generator is called after the next chunk has been read, so `is_last` is
/// exact rather than guessed.
///
/// # Examples
///
/// ```
/// use wireframe::client::ChunkInfo;
///
/// let info = ChunkInfo::new(2, 512, true);
/// assert_eq!(info.index(), 2);
/// assert_eq!(info.len(), 512);
/// assert!(info.is_last());
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChunkInfo {
    /// Zero-based index of the chunk about to be written.
    index: u64,
    /// Number of body bytes in the chunk.
    len: usize,
    /// Whether this chunk completes the body.
    is_last: bool,
}

impl ChunkInfo {
    /// Describe one outbound chunk.
    #[must_use]
    pub const fn new(index: u64, len: usize, is_last: bool) -> Self {
        Self {
            index,
            len,
            is_last,
        }
    }

    /// Return the zero-based chunk index.
    #[must_use]
    pub const fn index(&self) -> u64 { self.index }

    /// Return the number of body bytes carried by this chunk.
    #[must_use]
    pub const fn len(&self) -> usize { self.len }

    /// Return whether this chunk carries no body bytes.
    ///
    /// The streaming send never emits an empty chunk, so this is `false` for
    /// every value produced by Wireframe. It accompanies [`Self::len`] for the
    /// usual container convention.
    #[must_use]
    pub const fn is_empty(&self) -> bool { self.len == 0 }

    /// Return whether this chunk completes the body.
    #[must_use]
    pub const fn is_last(&self) -> bool { self.is_last }
}

impl<S, T, C, F> super::super::WireframeClient<S, T, C, F>
where
    S: Serializer + Send + Sync,
    T: ClientStream,
    F: FrameCodec,
{
    /// Send a large body with a header generated for each chunk.
    ///
    /// The generator is called once per emitted chunk with a [`ChunkInfo`]
    /// describing that chunk, and returns the header bytes to prepend. It may
    /// therefore encode the chunk length, a sequence number, and whether the
    /// chunk is final. The static
    /// [`send_streaming`](super::super::WireframeClient::send_streaming) form
    /// remains available when one header suits every chunk.
    ///
    /// The chunk size defaults to the codec's
    /// [`max_payload_length`](crate::codec::FrameCodec::max_payload_length)
    /// less the declared
    /// [`max_header_len`](SendStreamingConfig::with_max_header_len), and a
    /// larger configured size is capped to that. The declared header length
    /// must be positive: the generator cannot be sized without it. A generated
    /// header longer than the declaration, or header plus chunk larger than the
    /// payload budget, is rejected before that frame is written.
    ///
    /// The timeout, request-hook, error-hook, and partial-failure semantics are
    /// identical to
    /// [`send_streaming`](super::super::WireframeClient::send_streaming): the
    /// timeout covers the lookahead reads as well as the writes, and frames
    /// already written remain sent.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError`] if:
    ///
    /// - `max_header_len` is zero or at least the codec's `max_payload_length`.
    /// - A generated header exceeds the declared length or the frame exceeds the payload budget.
    /// - A transport I/O error occurs during a read or frame send.
    /// - The configured timeout elapses.
    ///
    /// The error hook is invoked before any error is returned.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use wireframe::client::{ChunkInfo, SendStreamingConfig, WireframeClient};
    ///
    /// # #[tokio::main]
    /// async fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let mut client = WireframeClient::builder()
    ///     .connect("127.0.0.1:9000".parse()?)
    ///     .await?;
    ///
    /// // A four-byte big-endian length and a one-byte final-fragment flag.
    /// let mut header_for = |info: ChunkInfo| {
    ///     let len = u32::try_from(info.len()).expect("chunk fits in u32");
    ///     let mut header = Vec::with_capacity(5);
    ///     header.extend_from_slice(&len.to_be_bytes());
    ///     header.push(u8::from(info.is_last()));
    ///     header
    /// };
    ///
    /// let body = vec![0_u8; 4096];
    /// let config = SendStreamingConfig::default()
    ///     .with_chunk_size(512)
    ///     .with_max_header_len(5);
    /// let outcome = client
    ///     .send_streaming_with_header(&mut header_for, &body[..], config)
    ///     .await?;
    /// assert_eq!(outcome.frames_sent(), 8);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn send_streaming_with_header<R, H>(
        &mut self,
        mut header_for: H,
        body_reader: R,
        config: SendStreamingConfig,
    ) -> Result<SendStreamingOutcome, ClientError>
    where
        R: AsyncRead + Unpin,
        H: FnMut(ChunkInfo) -> Vec<u8>,
    {
        let max_payload_length = self.codec.max_payload_length();
        let plan = match dynamic_chunk_size(max_payload_length, &config) {
            Ok(chunk_size) => StreamingPlan {
                chunk_size,
                timeout: config.timeout(),
                max_header_len: config.max_header_len(),
                lookahead: true,
            },
            Err(err) => {
                self.invoke_error_hook(&err).await;
                return Err(err);
            }
        };
        self.drive_streaming_send(&mut header_for, body_reader, plan)
            .await
    }
}
