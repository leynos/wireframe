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

/// Configuration for a failing stream write attempt.
struct WriteFailure {
    /// Number of accepted writes before every later attempt fails.
    writes_before_failure: usize,
    /// Write attempts observed, accepted and failed alike.
    attempts: Arc<AtomicUsize>,
}

/// Server-side duplex stream with an optional failing write attempt.
///
/// A single `AsyncRead`/`AsyncWrite` wrapper avoids duplicating delegation
/// across an enum while keeping failure state optional for healthy scenarios.
pub(super) struct ServerStream {
    inner: DuplexStream,
    failure: Option<WriteFailure>,
}

impl ServerStream {
    /// Build a healthy server stream.
    pub(super) const fn plain(inner: DuplexStream) -> Self {
        Self {
            inner,
            failure: None,
        }
    }

    /// Build a server stream that fails after `writes_before_failure` writes.
    pub(super) const fn failing(
        inner: DuplexStream,
        writes_before_failure: usize,
        attempts: Arc<AtomicUsize>,
    ) -> Self {
        Self {
            inner,
            failure: Some(WriteFailure {
                writes_before_failure,
                attempts,
            }),
        }
    }

    /// Record one completed or failed write attempt when failure is tracked.
    fn record_attempt(&self) {
        if let Some(failure) = &self.failure {
            failure.attempts.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// Return whether this stream has exhausted its accepted write budget.
    fn is_exhausted(&self) -> bool {
        self.failure.as_ref().is_some_and(|failure| {
            failure.attempts.load(Ordering::SeqCst) >= failure.writes_before_failure
        })
    }
}

impl AsyncRead for ServerStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for ServerStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if this.is_exhausted() {
            this.record_attempt();
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "test transport fails its second write",
            )));
        }
        match Pin::new(&mut this.inner).poll_write(cx, buf) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(result) => {
                this.record_attempt();
                Poll::Ready(result)
            }
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}
