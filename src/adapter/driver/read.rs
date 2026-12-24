//! Bounded inbound frame reading for the native driver.
//!
//! The driver owns the read buffer and enforces the inbound byte cap: a
//! decoder error is malformed input, a buffer that cannot hold the next frame
//! is resource exhaustion, and a transport failure is distinct from both.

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
    loop {
        match decoder.decode(buf) {
            Ok(Decoded::Frame(frame)) => return Ok(Some(frame)),
            Ok(Decoded::NeedMoreBytes) => {}
            Err(error) => return Err(NativeSessionError::malformed(error)),
        }
        if buf.len() >= inbound_cap {
            return Err(NativeSessionError::ResourceExhausted {
                kind: ResourceKind::InboundBytes,
            });
        }
        let remaining = inbound_cap.saturating_sub(buf.len());
        let limit = remaining.min(READ_CHUNK);
        let (target, _) = chunk.split_at_mut(limit);
        let read = reader
            .read(target)
            .await
            .map_err(NativeSessionError::Transport)?;
        if read == 0 {
            return if buf.is_empty() {
                Ok(None)
            } else {
                Err(NativeSessionError::malformed(TruncatedFrame))
            };
        }
        let Some(bytes) = chunk.get(..read) else {
            return Err(NativeSessionError::malformed(TruncatedFrame));
        };
        buf.extend_from_slice(bytes);
    }
}
