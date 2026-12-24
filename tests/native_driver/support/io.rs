//! Driver-test helpers: failing transport, framing helpers and preparation.

use std::{
    io,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf};
use wireframe::{
    adapter::{NativeAdapter, NativeApp, NativeFraming, NativeHandler, PreparedNativeApp},
    app::PrepareError,
};

/// Test transport that fails every read and write.
pub struct FailingIo;

impl AsyncRead for FailingIo {
    fn poll_read(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Poll::Ready(Err(io::Error::other("test transport read failure")))
    }
}

impl AsyncWrite for FailingIo {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Poll::Ready(Err(io::Error::other("test transport write failure")))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Err(io::Error::other("test transport flush failure")))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// Read one newline-terminated line from `stream`.
pub async fn read_line<S: AsyncRead + Unpin>(stream: &mut S) -> io::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let mut line = Vec::new();
    loop {
        let byte = stream.read_u8().await?;
        if byte == b'\n' {
            return Ok(line);
        }
        line.push(byte);
    }
}

/// Write one newline-terminated line to `stream`.
pub async fn write_line<S: AsyncWrite + Unpin>(stream: &mut S, bytes: &[u8]) -> io::Result<()> {
    stream.write_all(bytes).await?;
    stream.write_all(b"\n").await?;
    stream.flush().await
}

/// Write raw bytes without a trailing newline.
pub async fn write_raw<S: AsyncWrite + Unpin>(stream: &mut S, bytes: &[u8]) -> io::Result<()> {
    stream.write_all(bytes).await?;
    stream.flush().await
}

/// Result type used by the driver tests.
pub type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

/// Prepare a native application and share it for spawning.
///
/// # Errors
///
/// Returns [`PrepareError`] when preparation fails.
pub async fn prepare<A, Fr, H, C>(
    app: NativeApp<A, Fr, H, C>,
) -> Result<Arc<PreparedNativeApp<A, Fr, H, C>>, PrepareError>
where
    A: NativeAdapter,
    Fr: NativeFraming<Inbound = A::Inbound, Outbound = A::Outbound>,
    H: NativeHandler<A>,
    C: Send + 'static,
{
    Ok(Arc::new(app.prepare().await?))
}

/// Expect a failed connection result whose message contains `needle`.
///
/// # Errors
///
/// Returns an error when the result succeeded or the message differs.
pub fn expect_error(result: io::Result<()>, needle: &str) -> TestResult {
    match result {
        Ok(()) => Err(format!("expected an error containing {needle:?}, got Ok").into()),
        Err(error) => {
            let text = error.to_string();
            if text.contains(needle) {
                Ok(())
            } else {
                Err(format!("expected error containing {needle:?}, got {text:?}").into())
            }
        }
    }
}

/// Split a duplex pair and return the client and server halves.
pub fn duplex() -> (DuplexStream, DuplexStream) { tokio::io::duplex(4096) }
