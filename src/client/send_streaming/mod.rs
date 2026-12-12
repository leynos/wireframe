//! Outbound streaming send methods for the wireframe client.
//!
//! These methods enable sending large request bodies as multiple frames by
//! reading from an [`AsyncRead`] source and emitting protocol-framed chunks.
//! This is the outbound counterpart to inbound streaming via
//! [`RequestBodyStream`](crate::request::RequestBodyStream).
//!
//! [`send_streaming`](super::WireframeClient::send_streaming) prepends one
//! caller-provided header to every chunk.
//! [`send_streaming_with_header`](super::WireframeClient::send_streaming_with_header)
//! instead calls a header generator for each emitted chunk, so a protocol can
//! encode a per-chunk length, sequence number, or final-fragment flag. The
//! helper handles chunking, flushing, timeouts, and error-hook integration —
//! keeping header semantics protocol-defined while Wireframe provides the
//! shared transport plumbing. Both forms write the caller's frames directly;
//! they do not apply the client's transparent transport fragmentation.
//!
//! See ADR 0002 § 4 for the design rationale.

use tokio::io::AsyncRead;

use super::{ClientError, runtime::ClientStream};
use crate::{codec::FrameCodec, serializer::Serializer};

mod config;
mod core;
mod header;

use core::{StreamingPlan, effective_chunk_size};

pub use config::{SendStreamingConfig, SendStreamingOutcome};
pub use header::ChunkInfo;

impl<S, T, C, F> super::WireframeClient<S, T, C, F>
where
    S: Serializer + Send + Sync,
    T: ClientStream,
    F: FrameCodec,
{
    /// Send a large body as multiple frames, reading from an async source.
    ///
    /// Each emitted frame consists of `frame_header` followed by up to
    /// `chunk_size` bytes read from `body_reader`. The chunk size defaults
    /// to `max_payload_length - frame_header.len()` when not explicitly
    /// configured via [`SendStreamingConfig::with_chunk_size`], and a larger
    /// configured size is capped to it.
    ///
    /// [`max_payload_length`](crate::codec::FrameCodec::max_payload_length)
    /// is the codec's payload budget. It equals `max_frame_length` unless the
    /// encoder accepts less, because the codec counts bytes of its own against
    /// the frame or its length field cannot declare the configured limit, so a
    /// frame never exceeds what the encoder accepts.
    ///
    /// Every frame carries the same header. For a header that varies per chunk,
    /// use
    /// [`send_streaming_with_header`](super::WireframeClient::send_streaming_with_header).
    ///
    /// # Timeout semantics
    ///
    /// When a timeout is configured, it wraps the entire operation. If the
    /// timeout elapses, no further frames are emitted and
    /// `std::io::ErrorKind::TimedOut` is returned. Any frames already sent
    /// remain sent — callers must assume the operation may have been
    /// partially successful. A `TimedOut` error is a transport-level write
    /// failure; the connection SHOULD be terminated and MUST NOT be reused
    /// (see ADR 0002, §4).
    ///
    /// # Request hooks
    ///
    /// The outbound hook chain runs on every emitted header-plus-chunk frame,
    /// with `FrameOrigin::StreamChunk { index }`. The index is zero-based and
    /// counts frames already written in the current operation. A hook may
    /// rewrite the frame or reject it with `ClientError::HookRejected`.
    /// Every rejection leaves the connection unusable: an earlier hook may
    /// have changed state the peer has not seen, and a rejection after index
    /// zero has already written part of the body. A pooled client recycles
    /// the socket; a direct client is not closed automatically, so its caller
    /// must close and reconnect before sending again. Reconnecting does not
    /// reset state captured in a hook closure.
    ///
    /// The error hook is invoked after the send loop returns, outside the
    /// configured timeout. A rejection therefore keeps its `HookRejected`
    /// identity and is notified even when the handler outlives the deadline.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError`] if:
    ///
    /// - The frame header is as long as or longer than the codec's `max_payload_length` (no room
    ///   for body data).
    /// - A transport I/O error occurs during a frame send.
    /// - The configured timeout elapses.
    ///
    /// The error hook is invoked before any error is returned.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use std::{net::SocketAddr, time::Duration};
    ///
    /// use wireframe::client::{ClientError, SendStreamingConfig, WireframeClient};
    ///
    /// # #[tokio::main]
    /// # async fn main() -> Result<(), ClientError> {
    /// let addr: SocketAddr = "127.0.0.1:9000".parse().expect("valid socket address");
    /// let mut client = WireframeClient::builder().connect(addr).await?;
    ///
    /// let header = b"\x01\x02";
    /// let body = b"hello, streaming world!";
    /// let config = SendStreamingConfig::default()
    ///     .with_chunk_size(8)
    ///     .with_timeout(Duration::from_secs(5));
    ///
    /// let outcome = client.send_streaming(header, &body[..], config).await?;
    /// println!("sent {} frames", outcome.frames_sent());
    /// # Ok(())
    /// # }
    /// ```
    pub async fn send_streaming<R: AsyncRead + Unpin>(
        &mut self,
        frame_header: &[u8],
        body_reader: R,
        config: SendStreamingConfig,
    ) -> Result<SendStreamingOutcome, ClientError> {
        let max_payload_length = self.codec.max_payload_length();
        let plan = match effective_chunk_size(frame_header.len(), max_payload_length, &config) {
            Ok(chunk_size) => StreamingPlan {
                chunk_size,
                timeout: config.timeout(),
                max_header_len: frame_header.len(),
                lookahead: false,
            },
            Err(err) => {
                self.invoke_error_hook(&err).await;
                return Err(err);
            }
        };
        let mut header_fn = |_info: ChunkInfo| frame_header.to_vec();
        self.drive_streaming_send(&mut header_fn, body_reader, plan)
            .await
    }
}
