//! Bounded inbound frame reading for the native driver.
//!
//! The driver owns the read buffer and enforces the inbound byte cap: a
//! decoder error is malformed input, a buffer that cannot hold the next frame
//! is resource exhaustion, and a transport failure is distinct from both.
//! Bytes a decoder consumes into its own state are counted toward the cap of
//! the frame in progress, so an incremental decoder cannot exceed the cap or
//! hide a truncated frame at end of stream.

use bytes::BytesMut;
use tokio::io::{AsyncRead, AsyncReadExt};

use crate::adapter::{Decoded, NativeDecoder, NativeSessionError, ResourceKind};

/// Bytes requested per read call when the remaining cap allows it.
const READ_CHUNK: usize = 4096;

/// A stream ended with bytes that never formed a complete frame.
#[derive(Debug, thiserror::Error)]
#[error("truncated frame at end of stream")]
struct TruncatedFrame;

/// Read until the decoder yields a frame.
///
/// Ok(None) reports clean end of stream with an empty buffer.
///
/// # Errors
///
/// Returns [`NativeSessionError::Malformed`] on a decoder error or a truncated
/// trailing frame, [`NativeSessionError::ResourceExhausted`] when the buffer
/// would exceed `inbound_cap`, and [`NativeSessionError::Transport`] on a read
/// failure.
pub(super) async fn read_frame<R, D>(
    reader: &mut R,
    decoder: &mut D,
    buf: &mut BytesMut,
    inbound_cap: usize,
) -> Result<Option<D::Frame>, NativeSessionError>
where
    R: AsyncRead + Unpin,
    D: NativeDecoder,
{
    let mut chunk = [0_u8; READ_CHUNK];
    // Bytes the decoder consumed into its own state for the frame in progress.
    let mut consumed = 0_usize;
    loop {
        let before = buf.len();
        match accept_frame(decoder, buf)? {
            Some(frame) => return Ok(Some(frame)),
            None => consumed = consumed.saturating_add(before.saturating_sub(buf.len())),
        }
        let buffered = consumed.saturating_add(buf.len());
        if buffered >= inbound_cap {
            return Err(NativeSessionError::ResourceExhausted {
                kind: ResourceKind::InboundBytes,
            });
        }
        let limit = inbound_cap.saturating_sub(buffered);
        if !fill_chunk(reader, buf, &mut chunk, limit).await? {
            return eof_result(buf, consumed);
        }
    }
}

/// Ask the decoder for a frame, reporting malformed bytes as an error.
fn accept_frame<D>(
    decoder: &mut D,
    buf: &mut BytesMut,
) -> Result<Option<D::Frame>, NativeSessionError>
where
    D: NativeDecoder,
{
    match decoder.decode(buf) {
        Ok(Decoded::Frame(frame)) => Ok(Some(frame)),
        Ok(Decoded::NeedMoreBytes) => Ok(None),
        Err(error) => Err(NativeSessionError::malformed(error)),
    }
}

/// Append one bounded read to `buf`, returning `false` at end of stream.
async fn fill_chunk<R>(
    reader: &mut R,
    buf: &mut BytesMut,
    chunk: &mut [u8; READ_CHUNK],
    allowance: usize,
) -> Result<bool, NativeSessionError>
where
    R: AsyncRead + Unpin,
{
    let limit = allowance.min(READ_CHUNK);
    let (target, _) = chunk.split_at_mut(limit);
    let read = reader
        .read(target)
        .await
        .map_err(NativeSessionError::Transport)?;
    if read == 0 {
        return Ok(false);
    }
    let Some(bytes) = chunk.get(..read) else {
        return Err(NativeSessionError::malformed(TruncatedFrame));
    };
    buf.extend_from_slice(bytes);
    Ok(true)
}

/// Report clean end of stream for an empty frame, or a truncated frame.
fn eof_result<T>(buf: &BytesMut, consumed: usize) -> Result<Option<T>, NativeSessionError> {
    if consumed == 0 && buf.is_empty() {
        Ok(None)
    } else {
        Err(NativeSessionError::malformed(TruncatedFrame))
    }
}
