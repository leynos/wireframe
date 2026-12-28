//! Driver-test helpers: failing transport, framing helpers and preparation.
//!
//! Prepare native applications and exchange line frames with their peers.
//! Transport wrappers inject failures during writes, flushes or shutdown.

use std::{
    io,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
};

use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf},
    sync::Notify,
};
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

/// Which write-half close operation a [`CloseFaultIo`] fails or stalls.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CloseFault {
    /// Both close operations succeed and the read side ends cleanly.
    Clean,
    /// The flush fails with `BrokenPipe`; shutdown succeeds.
    FlushFails,
    /// The flush succeeds; shutdown fails with `ConnectionReset`.
    ShutdownFails,
    /// Flush and shutdown both stay pending forever.
    Stalled,
    /// The flush succeeds; shutdown stays pending forever.
    ShutdownStalled,
}

/// Transport that ends the read side cleanly and injects one close fault.
pub struct CloseFaultIo {
    /// Fault reported by the write-half close operations.
    fault: CloseFault,
}

impl CloseFaultIo {
    /// Build a transport reporting `fault` on the write-half close.
    pub const fn new(fault: CloseFault) -> Self { Self { fault } }
}

impl AsyncRead for CloseFaultIo {
    fn poll_read(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for CloseFaultIo {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.fault {
            CloseFault::Clean | CloseFault::ShutdownFails | CloseFault::ShutdownStalled => {
                Poll::Ready(Ok(()))
            }
            CloseFault::FlushFails => Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "test transport flush failure",
            ))),
            CloseFault::Stalled => Poll::Pending,
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.fault {
            CloseFault::Clean | CloseFault::FlushFails => Poll::Ready(Ok(())),
            CloseFault::ShutdownFails => Poll::Ready(Err(io::Error::new(
                io::ErrorKind::ConnectionReset,
                "test transport shutdown failure",
            ))),
            CloseFault::Stalled | CloseFault::ShutdownStalled => Poll::Pending,
        }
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

/// Transport that accepts `pending_after` written bytes and then reports
/// `Pending` forever, announcing the pending state through `blocked` and
/// `notify`.
///
/// The test awaits `notify` before requesting a drain, so the pending write is
/// observed rather than inferred from timing.
pub struct PendingWrite {
    /// Server end of the duplex transport.
    inner: DuplexStream,
    /// Written bytes accepted before every write reports `Pending`.
    pending_after: usize,
    /// Written bytes accepted so far.
    written: usize,
    /// Set once a write is reported `Pending`.
    blocked: Arc<AtomicBool>,
    /// Signalled when a write is reported `Pending`.
    notify: Arc<Notify>,
}

impl PendingWrite {
    /// Wrap `inner`, reporting `Pending` once `pending_after` bytes are written.
    pub const fn new(
        inner: DuplexStream,
        pending_after: usize,
        blocked: Arc<AtomicBool>,
        notify: Arc<Notify>,
    ) -> Self {
        Self {
            inner,
            pending_after,
            written: 0,
            blocked,
            notify,
        }
    }
}

impl AsyncRead for PendingWrite {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for PendingWrite {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if this.written >= this.pending_after {
            this.blocked.store(true, Ordering::SeqCst);
            this.notify.notify_one();
            return Poll::Pending;
        }
        let allowed = this.pending_after - this.written;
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
