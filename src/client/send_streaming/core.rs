//! Shared machinery for the two outbound streaming send forms.
//!
//! Both forms read body chunks, ask for a header, run the outbound hook chain,
//! and write one frame at a time. A generated header needs an exact
//! final-fragment flag, so that form reads one chunk ahead; the static form
//! writes each chunk as it is read. The lookahead and every write stay inside
//! the caller's timeout.

use std::{io, time::Duration};

use bytes::Bytes;
use futures::SinkExt;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

use super::{
    ChunkInfo,
    config::{SendStreamingConfig, SendStreamingOutcome},
};
use crate::{
    client::{ClientError, FrameOrigin, WireframeClient, runtime::ClientStream},
    codec::FrameCodec,
    serializer::Serializer,
};

/// Result of one read from the body source.
pub(super) enum ReadChunk {
    /// End of input: no more bytes are available.
    Eof,
    /// Successfully read `n` bytes into the buffer.
    Bytes(usize),
    /// An I/O error occurred during the read.
    Err(ClientError),
}

/// Parameters shared by both streaming send forms.
pub(super) struct StreamingPlan {
    /// Maximum body bytes read into one chunk buffer.
    pub(super) chunk_size: usize,
    /// Deadline covering lookahead, header generation, and writes.
    pub(super) timeout: Option<Duration>,
    /// Largest header the generator may produce for one chunk.
    pub(super) max_header_len: usize,
    /// Whether to read one chunk ahead to determine the final chunk.
    ///
    /// Only a generated header needs this. The static form writes each chunk
    /// as it is read, so a live source that never reports end-of-input still
    /// emits every complete chunk.
    pub(super) lookahead: bool,
}

impl<S, T, C, F> WireframeClient<S, T, C, F>
where
    S: Serializer + Send + Sync,
    T: ClientStream,
    F: FrameCodec,
{
    /// Drive one streaming send under its optional timeout.
    pub(super) async fn drive_streaming_send<R, H>(
        &mut self,
        header_fn: &mut H,
        body_reader: R,
        plan: StreamingPlan,
    ) -> Result<SendStreamingOutcome, ClientError>
    where
        R: AsyncRead + Unpin,
        H: FnMut(ChunkInfo) -> Vec<u8>,
    {
        let result = match plan.timeout {
            Some(duration) => {
                match tokio::time::timeout(
                    duration,
                    self.stream_loop(header_fn, body_reader, &plan),
                )
                .await
                {
                    Ok(result) => result,
                    Err(_elapsed) => {
                        // Shut down the write side so buffered codec state
                        // cannot leak into subsequent operations.
                        drop(self.framed.get_mut().shutdown().await);
                        Err(ClientError::from(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "streaming send timed out",
                        )))
                    }
                }
            }
            None => self.stream_loop(header_fn, body_reader, &plan).await,
        };

        // Notify outside the timeout. A hook rejection must be reported as
        // such even when its error handler outlives a configured deadline.
        if let Err(ref err) = result {
            self.invoke_error_hook(err).await;
        }
        result
    }

    /// Read chunks one ahead and emit a frame for each.
    async fn stream_loop<R, H>(
        &mut self,
        header_fn: &mut H,
        mut body_reader: R,
        plan: &StreamingPlan,
    ) -> Result<SendStreamingOutcome, ClientError>
    where
        R: AsyncRead + Unpin,
        H: FnMut(ChunkInfo) -> Vec<u8>,
    {
        if plan.lookahead {
            self.stream_loop_lookahead(header_fn, &mut body_reader, plan)
                .await
        } else {
            self.stream_loop_direct(header_fn, &mut body_reader, plan)
                .await
        }
    }

    /// Emit each chunk as it is read, with no read-ahead.
    async fn stream_loop_direct<R, H>(
        &mut self,
        header_fn: &mut H,
        body_reader: &mut R,
        plan: &StreamingPlan,
    ) -> Result<SendStreamingOutcome, ClientError>
    where
        R: AsyncRead + Unpin,
        H: FnMut(ChunkInfo) -> Vec<u8>,
    {
        let mut buffer = vec![0u8; plan.chunk_size];
        let mut frames_sent: u64 = 0;

        loop {
            let len = match read_chunk(body_reader, &mut buffer).await {
                ReadChunk::Eof => return Ok(SendStreamingOutcome::new(frames_sent)),
                ReadChunk::Bytes(len) => len,
                ReadChunk::Err(err) => return Err(err),
            };
            let info = ChunkInfo::new(frames_sent, len, false);
            let header = generate_header(header_fn, plan, info)?;
            let chunk = buffer
                .get(..len)
                .ok_or_else(|| invalid_input("chunk length exceeds its buffer"))?;
            self.emit_stream_frame(&header, chunk, frames_sent).await?;
            frames_sent = frames_sent.saturating_add(1);
        }
    }

    /// Read one chunk ahead so the generator knows whether a chunk is final.
    async fn stream_loop_lookahead<R, H>(
        &mut self,
        header_fn: &mut H,
        body_reader: &mut R,
        plan: &StreamingPlan,
    ) -> Result<SendStreamingOutcome, ClientError>
    where
        R: AsyncRead + Unpin,
        H: FnMut(ChunkInfo) -> Vec<u8>,
    {
        let chunk_size = plan.chunk_size;
        let mut current = vec![0u8; chunk_size];
        let mut next = vec![0u8; chunk_size];
        let mut current_len = match read_chunk(body_reader, &mut current).await {
            ReadChunk::Eof => return Ok(SendStreamingOutcome::new(0)),
            ReadChunk::Bytes(len) => len,
            ReadChunk::Err(err) => return Err(err),
        };
        let mut frames_sent: u64 = 0;

        loop {
            let (next_len, is_last) = match read_chunk(body_reader, &mut next).await {
                ReadChunk::Eof => (0, true),
                ReadChunk::Bytes(len) => (len, false),
                ReadChunk::Err(err) => return Err(err),
            };
            let info = ChunkInfo::new(frames_sent, current_len, is_last);
            let header = generate_header(header_fn, plan, info)?;
            let chunk = current
                .get(..current_len)
                .ok_or_else(|| invalid_input("chunk length exceeds its buffer"))?;
            self.emit_stream_frame(&header, chunk, frames_sent).await?;
            frames_sent = frames_sent.saturating_add(1);

            if is_last {
                return Ok(SendStreamingOutcome::new(frames_sent));
            }
            std::mem::swap(&mut current, &mut next);
            current_len = next_len;
        }
    }

    /// Run hooks and write one header-plus-chunk frame.
    async fn emit_stream_frame(
        &mut self,
        header: &[u8],
        chunk: &[u8],
        index: u64,
    ) -> Result<(), ClientError> {
        let capacity = header
            .len()
            .checked_add(chunk.len())
            .ok_or_else(|| invalid_input("streaming frame length overflow"))?;
        if capacity > self.codec.max_payload_length() {
            return Err(invalid_input(
                "generated header and chunk exceed the codec payload limit",
            ));
        }
        let mut payload = Vec::with_capacity(capacity);
        payload.extend_from_slice(header);
        payload.extend_from_slice(chunk);

        let origin = FrameOrigin::StreamChunk { index };
        if let Err(source) = self.invoke_outbound_hooks(&mut payload, origin, None) {
            return Err(ClientError::HookRejected { origin, source });
        }
        self.framed
            .send(self.codec.wrap_payload(Bytes::from(payload)))
            .await
            .map_err(ClientError::from)
    }
}

/// Ask the generator for one chunk's header and enforce its declaration.
fn generate_header<H>(
    header_fn: &mut H,
    plan: &StreamingPlan,
    info: ChunkInfo,
) -> Result<Vec<u8>, ClientError>
where
    H: FnMut(ChunkInfo) -> Vec<u8>,
{
    let header = header_fn(info);
    if header.len() > plan.max_header_len {
        return Err(invalid_input(
            "generated header exceeds the declared max header length",
        ));
    }
    Ok(header)
}

/// Read the next chunk from `reader` into `buf`, classifying the outcome.
pub(super) async fn read_chunk<R: AsyncRead + Unpin>(reader: &mut R, buf: &mut [u8]) -> ReadChunk {
    match reader.read(buf).await {
        Ok(0) => ReadChunk::Eof,
        Ok(n) => ReadChunk::Bytes(n),
        Err(e) => ReadChunk::Err(ClientError::from(e)),
    }
}

/// Compute the effective chunk size for a static header.
///
/// Returns an error if the header alone fills (or exceeds) the maximum payload
/// length, leaving no room for body data, or if the resolved chunk size is
/// zero.
pub(super) fn effective_chunk_size(
    header_len: usize,
    max_payload_length: usize,
    config: &SendStreamingConfig,
) -> Result<usize, ClientError> {
    if header_len >= max_payload_length {
        return Err(invalid_input(concat!(
            "frame header length meets or exceeds the codec payload limit; ",
            "no room for body data",
        )));
    }
    let available = max_payload_length.saturating_sub(header_len);
    resolve_chunk_size(available, config)
}

/// Compute the effective chunk size for a generated header.
///
/// The declared header budget must be positive and fit the codec payload
/// budget; the resolved chunk size must leave room for at least one body byte.
pub(super) fn dynamic_chunk_size(
    max_payload_length: usize,
    config: &SendStreamingConfig,
) -> Result<usize, ClientError> {
    let header_budget = config.max_header_len();
    if header_budget == 0 {
        return Err(invalid_input(concat!(
            "send_streaming_with_header requires a positive max header length; ",
            "call SendStreamingConfig::with_max_header_len",
        )));
    }
    if header_budget >= max_payload_length {
        return Err(invalid_input(concat!(
            "declared header length meets or exceeds the codec payload limit; ",
            "no room for body data",
        )));
    }
    let available = max_payload_length.saturating_sub(header_budget);
    resolve_chunk_size(available, config)
}

/// Resolve the configured or available chunk size and reject zero.
fn resolve_chunk_size(
    available: usize,
    config: &SendStreamingConfig,
) -> Result<usize, ClientError> {
    let size = config
        .chunk_size()
        .map_or(available, |requested| requested.min(available));
    if size == 0 {
        return Err(invalid_input("chunk size must be greater than zero"));
    }
    Ok(size)
}

/// Build an `InvalidInput` client error.
fn invalid_input(message: &'static str) -> ClientError {
    ClientError::from(io::Error::new(io::ErrorKind::InvalidInput, message))
}
