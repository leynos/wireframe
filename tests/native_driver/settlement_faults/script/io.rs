//! Scripted framing and limited-write transport for fault-script tests.
//!
//! The decoder supplies line frames to the scripted adapter. The transport limits
//! writes so the runner can exercise failures during outbound delivery.

use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};

use bytes::BytesMut;
use tokio::io::{AsyncRead, AsyncWrite, DuplexStream, ReadBuf};
use wireframe::adapter::{Decoded, FrameLimits, NativeDecoder, NativeEncoder, NativeFraming};

use super::{ScriptError, ScriptFrame, ScriptOutbound};

/// Line-delimited decoder for scripted inbound frames.
#[derive(Clone, Copy, Debug, Default)]
pub struct ScriptDecoder;

impl NativeDecoder for ScriptDecoder {
    type Frame = ScriptFrame;
    type Error = ScriptError;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Decoded<ScriptFrame>, ScriptError> {
        let Some(pos) = src.iter().position(|byte| *byte == b'\n') else {
            return Ok(Decoded::NeedMoreBytes);
        };
        let mut line = src.split_to(pos + 1);
        let _newline = line.split_off(pos);
        if line.is_empty() {
            return Err(ScriptError::Malformed);
        }
        Ok(Decoded::Frame(ScriptFrame {
            bytes: line.to_vec(),
        }))
    }
}

/// Line-delimited encoder that fails when the frame is marked.
#[derive(Clone, Copy, Debug, Default)]
pub struct ScriptEncoder;

impl NativeEncoder for ScriptEncoder {
    type Frame = ScriptOutbound;
    type Error = ScriptError;

    fn encode(&mut self, frame: ScriptOutbound, dst: &mut BytesMut) -> Result<(), ScriptError> {
        if frame.fail {
            return Err(ScriptError::Encode);
        }
        dst.extend_from_slice(&frame.bytes);
        dst.extend_from_slice(b"\n");
        Ok(())
    }
}

/// Framing factory for scripted frames.
#[derive(Clone, Copy, Debug, Default)]
pub struct ScriptFraming;

impl NativeFraming for ScriptFraming {
    type Inbound = ScriptFrame;
    type Outbound = ScriptOutbound;
    type Decoder = ScriptDecoder;
    type Encoder = ScriptEncoder;

    fn decoder(&self) -> ScriptDecoder { ScriptDecoder }

    fn encoder(&self) -> ScriptEncoder { ScriptEncoder }

    fn limits(&self) -> FrameLimits { FrameLimits::default() }
}

/// Transport that accepts `limit` written bytes and then fails writes.
pub struct LimitedWrite {
    inner: DuplexStream,
    limit: usize,
    written: usize,
}

impl LimitedWrite {
    /// Wrap `inner`, failing writes once `limit` bytes have been written.
    pub const fn new(inner: DuplexStream, limit: usize) -> Self {
        Self {
            inner,
            limit,
            written: 0,
        }
    }
}

impl AsyncRead for LimitedWrite {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for LimitedWrite {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if this.written >= this.limit {
            return Poll::Ready(Err(io::Error::other("scripted write failure")));
        }
        let allowed = this.limit - this.written;
        let len = buf.len().min(allowed);
        match Pin::new(&mut this.inner).poll_write(cx, buf.get(..len).unwrap_or_default()) {
            Poll::Ready(Ok(bytes)) => {
                this.written += bytes;
                Poll::Ready(Ok(bytes))
            }
            other => other,
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        Pin::new(&mut this.inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        Pin::new(&mut this.inner).poll_shutdown(cx)
    }
}
