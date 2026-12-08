//! Async stream adapter that replays leftover bytes.
//!
//! `RewindStream` emits any bytes buffered from a preamble read before
//! delegating reads and writes to the underlying stream.

use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// A stream adapter that replays buffered bytes before reading
/// from the underlying stream.
pub struct RewindStream<S> {
    /// Bytes already read with the preamble that must precede socket reads.
    leftover: Vec<u8>,
    /// Cursor into `leftover`; reset when the buffered prefix is exhausted.
    pos: usize,
    /// Underlying stream used after buffered bytes have been replayed.
    inner: S,
}

impl<S> RewindStream<S> {
    /// Create a new `RewindStream` that will yield `leftover` before
    /// delegating to `inner`.
    pub const fn new(leftover: Vec<u8>, inner: S) -> Self {
        Self {
            leftover,
            pos: 0,
            inner,
        }
    }

    /// Return a reference to the underlying stream.
    pub const fn inner(&self) -> &S { &self.inner }

    /// Return a mutable reference to the underlying stream.
    pub const fn inner_mut(&mut self) -> &mut S { &mut self.inner }

    /// Consume the wrapper and return the underlying stream.
    ///
    /// Note: any unread leftover bytes will be discarded. Use
    /// [`into_parts`](Self::into_parts) to preserve them.
    pub fn into_inner(self) -> S { self.inner }

    /// Consume the wrapper and return the stream with its unread bytes.
    ///
    /// The returned bytes are the part of the rewind buffer that has not been
    /// replayed yet, in the order they would have been read. An exhausted
    /// buffer yields an empty vector.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::rewind_stream::RewindStream;
    ///
    /// let stream = RewindStream::new(b"abc".to_vec(), Vec::<u8>::new());
    /// let (inner, unread) = stream.into_parts();
    /// assert_eq!(unread, b"abc");
    /// assert!(inner.is_empty());
    /// ```
    pub fn into_parts(mut self) -> (S, Vec<u8>) {
        let consumed = self.pos.min(self.leftover.len());
        let unread = self.leftover.split_off(consumed);
        (self.inner, unread)
    }
}

#[cfg(test)]
impl<S> RewindStream<S> {
    pub(crate) fn set_pos_for_tests(&mut self, pos: usize) { self.pos = pos; }

    pub(crate) fn pos_for_tests(&self) -> usize { self.pos }

    pub(crate) fn leftover_len_for_tests(&self) -> usize { self.leftover.len() }
}

impl<S: AsyncRead + Unpin> AsyncRead for RewindStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.pos != self.leftover.len() {
            let remaining = self.leftover.len().saturating_sub(self.pos);
            let to_copy = remaining.min(buf.remaining());
            let start = self.pos;
            let end = start + to_copy;
            if let Some(slice) = self.leftover.get(start..end) {
                buf.put_slice(slice);
            } else {
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "rewind buffer slice out of bounds",
                )));
            }
            self.pos += to_copy;
            return Poll::Ready(Ok(()));
        }

        // Reached only with pos == leftover.len(): the replay branch returns or errors.
        if !self.leftover.is_empty() {
            self.leftover.clear();
            self.pos = 0;
        }

        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for RewindStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

impl<S: Unpin> Unpin for RewindStream<S> {}

#[cfg(test)]
#[path = "rewind_stream_tests.rs"]
mod tests;
