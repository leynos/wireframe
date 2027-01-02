//! Capped outbound encoding and flushing for the native driver.
//!
//! Each frame is encoded into the driver-owned buffer, checked against the
//! outbound byte cap, written, and then the buffer is flushed before the driver
//! awaits a handler or reads another frame.

use bytes::BytesMut;
use tokio::io::{AsyncWrite, AsyncWriteExt};

use crate::adapter::{NativeEncoder, NativeSessionError, ResourceKind};

/// Encode and write every frame, then flush.
///
/// # Errors
///
/// Returns [`NativeSessionError::Adapter`] when the encoder fails,
/// [`NativeSessionError::ResourceExhausted`] when one encoded frame exceeds
/// `outbound_cap`, and [`NativeSessionError::Transport`] on a write or flush
/// failure.
pub(super) async fn write_frames<W, E>(
    writer: &mut W,
    encoder: &mut E,
    frames: impl IntoIterator<Item = E::Frame>,
    outbound_cap: usize,
) -> Result<(), NativeSessionError>
where
    W: AsyncWrite + Unpin,
    E: NativeEncoder,
{
    let mut frame_bytes = BytesMut::new();
    for frame in frames {
        frame_bytes.clear();
        encoder
            .encode(frame, &mut frame_bytes)
            .map_err(NativeSessionError::adapter)?;
        if frame_bytes.len() > outbound_cap {
            return Err(NativeSessionError::ResourceExhausted {
                kind: ResourceKind::OutboundBytes,
            });
        }
        writer
            .write_all(&frame_bytes)
            .await
            .map_err(NativeSessionError::Transport)?;
    }
    writer
        .flush()
        .await
        .map_err(NativeSessionError::Transport)?;
    Ok(())
}
