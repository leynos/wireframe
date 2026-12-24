//! Server transport wrapper that fails a chosen fragment write.
//!
//! The unified codec scenarios run over an in-memory duplex stream. Wrapping
//! its server end lets a scenario make the second physical frame write fail
//! while keeping the client side healthy enough to observe the first frame and
//! the following close.

use std::{
    io,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll},
};

use tokio::io::{AsyncRead, AsyncWrite, DuplexStream, ReadBuf};

/// Server-side stream with an optional failing write attempt.
pub(super) enum ServerStream {
    /// Healthy duplex stream.
    Plain(DuplexStream),
    /// Duplex stream whose write after `writes_before_failure` accepted writes
    /// fails with a broken pipe.
    Failing(FailingWriteStream<DuplexStream>),
}

impl ServerStream {
    /// Build a healthy server stream.
    pub(super) const fn plain(inner: DuplexStream) -> Self { Self::Plain(inner) }

    /// Build a server stream that fails after `writes_before_failure` writes.
    pub(super) const fn failing(
        inner: DuplexStream,
        writes_before_failure: usize,
        attempts: Arc<AtomicUsize>,
    ) -> Self {
        Self::Failing(FailingWriteStream::new(
            inner,
            writes_before_failure,
            attempts,
        ))
    }
}

impl AsyncRead for ServerStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(inner) => Pin::new(inner).poll_read(cx, buf),
            Self::Failing(inner) => Pin::new(inner).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for ServerStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(inner) => Pin::new(inner).poll_write(cx, buf),
            Self::Failing(inner) => Pin::new(inner).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(inner) => Pin::new(inner).poll_flush(cx),
            Self::Failing(inner) => Pin::new(inner).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(inner) => Pin::new(inner).poll_shutdown(cx),
            Self::Failing(inner) => Pin::new(inner).poll_shutdown(cx),
        }
    }
}

/// Duplex stream that fails a configured write attempt.
pub(super) struct FailingWriteStream<S> {
    /// Wrapped stream.
    inner: S,
    /// Number of written frames accepted before every later attempt fails.
    writes_before_failure: usize,
    /// Write attempts observed, accepted and failed alike.
    attempts: Arc<AtomicUsize>,
}

impl<S> FailingWriteStream<S> {
    /// Wrap `inner` so the write after `writes_before_failure` accepted writes
    /// fails.
    const fn new(inner: S, writes_before_failure: usize, attempts: Arc<AtomicUsize>) -> Self {
        Self {
            inner,
            writes_before_failure,
            attempts,
        }
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for FailingWriteStream<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if this.attempts.load(Ordering::SeqCst) >= this.writes_before_failure {
            this.attempts.fetch_add(1, Ordering::SeqCst);
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "test transport fails its second write",
            )));
        }
        match Pin::new(&mut this.inner).poll_write(cx, buf) {
            Poll::Ready(Ok(written)) => {
                this.attempts.fetch_add(1, Ordering::SeqCst);
                Poll::Ready(Ok(written))
            }
            Poll::Ready(Err(error)) => {
                this.attempts.fetch_add(1, Ordering::SeqCst);
                Poll::Ready(Err(error))
            }
            Poll::Pending => Poll::Pending,
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for FailingWriteStream<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_read(cx, buf)
    }
}
