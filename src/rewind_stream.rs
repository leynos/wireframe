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
mod tests {
    //! Coverage for rewind-buffer bounds and poll sequencing.
    //!
    //! `poll_read` returns from the replay branch as soon as a copy succeeds,
    //! so cleanup is reached only with `pos == leftover.len()`. This structure
    //! removes the guards that would otherwise yield equivalent mutants.

    use std::{
        io,
        pin::Pin,
        task::{Context, Poll},
    };

    use futures::task::noop_waker_ref;
    use rstest::rstest;
    use tokio::io::{AsyncRead, ReadBuf};

    use super::*;

    /// Inner stream that records how often `poll_read` reaches it.
    ///
    /// The reader is always ready: it yields `data` until exhausted and then
    /// reports end-of-file. Counting polls lets a test prove that
    /// `RewindStream` did not fall through to the inner stream while replay
    /// was still pending.
    struct CountingReader {
        data: &'static [u8],
        polls: usize,
    }

    impl CountingReader {
        const fn new(data: &'static [u8]) -> Self { Self { data, polls: 0 } }
    }

    impl AsyncRead for CountingReader {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            self.polls += 1;
            Pin::new(&mut self.data).poll_read(cx, buf)
        }
    }

    /// Poll `stream` once with a buffer of `capacity` bytes.
    ///
    /// Returns the bytes delivered by that single poll. Panics when the poll
    /// is not immediately ready with `Ok`, because these tests model an
    /// always-ready inner reader driven by a no-op waker.
    fn poll_once(stream: &mut RewindStream<CountingReader>, capacity: usize) -> Vec<u8> {
        let waker = noop_waker_ref();
        let mut cx = Context::from_waker(waker);
        let mut buffer = vec![0_u8; capacity];
        let mut read_buf = ReadBuf::new(&mut buffer);

        match RewindStream::poll_read(Pin::new(stream), &mut cx, &mut read_buf) {
            Poll::Ready(Ok(())) => read_buf.filled().to_vec(),
            other => panic!("expected a ready Ok poll, got {other:?}"),
        }
    }

    /// Expected observable state after a single poll.
    #[derive(Clone, Copy)]
    struct PollExpectation {
        /// Bytes delivered by the poll.
        bytes: &'static [u8],
        /// Total number of times the inner stream has been polled.
        inner_polls: usize,
        /// Cursor into the leftover buffer.
        pos: usize,
        /// Number of bytes still held in the leftover buffer.
        leftover_len: usize,
    }

    /// Poll `stream` once and assert the delivered bytes and replay state.
    ///
    /// Grouping the expectations keeps each test focused on its scenario
    /// while still checking every observable dimension of the replay state.
    fn assert_poll(
        stream: &mut RewindStream<CountingReader>,
        capacity: usize,
        expected: PollExpectation,
    ) {
        assert_eq!(poll_once(stream, capacity).as_slice(), expected.bytes);
        assert_eq!(stream.inner().polls, expected.inner_polls);
        assert_eq!(stream.pos_for_tests(), expected.pos);
        assert_eq!(stream.leftover_len_for_tests(), expected.leftover_len);
    }

    #[test]
    fn poll_read_returns_error_for_invalid_leftover_slice_bounds() {
        let mut stream = RewindStream::new(vec![1_u8, 2, 3], tokio::io::empty());
        stream.set_pos_for_tests(stream.leftover_len_for_tests() + 1);

        let waker = noop_waker_ref();
        let mut cx = Context::from_waker(waker);
        let mut buffer = [0_u8; 2];
        let mut read_buf = ReadBuf::new(&mut buffer);

        let mut pinned = Pin::new(&mut stream);
        let result = RewindStream::poll_read(Pin::as_mut(&mut pinned), &mut cx, &mut read_buf);

        match result {
            Poll::Ready(Err(err)) => assert_eq!(
                err.kind(),
                io::ErrorKind::UnexpectedEof,
                "err.kind() should equal io::ErrorKind::UnexpectedEof"
            ),
            other => panic!("expected UnexpectedEof, got {other:?}"),
        }
    }

    #[test]
    fn poll_read_replays_leftover_across_split_reads() {
        let mut stream = RewindStream::new(b"abcde".to_vec(), CountingReader::new(b"XYZ"));

        // Successive small buffers split the leftover into `ab`, `c` and `de`
        // without reaching the inner stream. Kills `!=` -> `==` on the outer
        // guard and deletion of `!` on the cleanup guard: the first would
        // clear the replayed prefix instead of delivering it, the second
        // would retain the exhausted leftover and stale cursor.
        assert_poll(
            &mut stream,
            2,
            PollExpectation {
                bytes: b"ab",
                inner_polls: 0,
                pos: 2,
                leftover_len: 5,
            },
        );
        assert_poll(
            &mut stream,
            1,
            PollExpectation {
                bytes: b"c",
                inner_polls: 0,
                pos: 3,
                leftover_len: 5,
            },
        );
        assert_poll(
            &mut stream,
            2,
            PollExpectation {
                bytes: b"de",
                inner_polls: 0,
                pos: 5,
                leftover_len: 5,
            },
        );

        // Replay is complete, so this poll clears it before reading the inner
        // stream. A retained leftover or stale cursor fails here.
        assert_poll(
            &mut stream,
            8,
            PollExpectation {
                bytes: b"XYZ",
                inner_polls: 1,
                pos: 0,
                leftover_len: 0,
            },
        );

        // The inner reader is now exhausted; a further poll reports EOF.
        assert_poll(
            &mut stream,
            8,
            PollExpectation {
                bytes: b"",
                inner_polls: 2,
                pos: 0,
                leftover_len: 0,
            },
        );
    }

    /// Replay sequences for a completing copy and a zero-capacity poll.
    ///
    /// A buffer larger than the leftover delivers exactly the leftover and
    /// leaves cleanup to the following read. A zero-capacity poll reports
    /// readiness without touching the inner stream or the cursor.
    #[rstest]
    #[case::completion_without_appending_inner_bytes(
        8,
        PollExpectation {
            bytes: b"abc",
            inner_polls: 0,
            pos: 3,
            leftover_len: 3,
        },
        8,
        PollExpectation {
            bytes: b"XYZ",
            inner_polls: 1,
            pos: 0,
            leftover_len: 0,
        },
    )]
    #[case::zero_capacity_replay_pending(
        0,
        PollExpectation {
            bytes: b"",
            inner_polls: 0,
            pos: 0,
            leftover_len: 3,
        },
        8,
        PollExpectation {
            bytes: b"abc",
            inner_polls: 0,
            pos: 3,
            leftover_len: 3,
        },
    )]
    fn poll_read_replay_sequence(
        #[case] first_capacity: usize,
        #[case] first_expectation: PollExpectation,
        #[case] second_capacity: usize,
        #[case] second_expectation: PollExpectation,
    ) {
        let mut stream = RewindStream::new(b"abc".to_vec(), CountingReader::new(b"XYZ"));

        assert_poll(&mut stream, first_capacity, first_expectation);
        assert_poll(&mut stream, second_capacity, second_expectation);
    }

    #[test]
    fn poll_read_clears_replayed_leftover_before_polling_inner() {
        let mut stream = RewindStream::new(b"abc".to_vec(), CountingReader::new(b"XYZ"));

        assert_poll(
            &mut stream,
            3,
            PollExpectation {
                bytes: b"abc",
                inner_polls: 0,
                pos: 3,
                leftover_len: 3,
            },
        );

        // Replay is complete, so the next poll clears it before delegating.
        // With no buffer space the inner read yields nothing, but it must be
        // reached exactly once. Deleting `!` on the cleanup guard would retain
        // the leftover and cursor.
        assert_poll(
            &mut stream,
            0,
            PollExpectation {
                bytes: b"",
                inner_polls: 1,
                pos: 0,
                leftover_len: 0,
            },
        );
        assert_poll(
            &mut stream,
            8,
            PollExpectation {
                bytes: b"XYZ",
                inner_polls: 2,
                pos: 0,
                leftover_len: 0,
            },
        );
    }

    proptest::proptest! {
        /// `into_parts` returns exactly the bytes the replay cursor has not
        /// delivered, for every buffer and cursor position.
        #[test]
        fn into_parts_returns_the_unreplayed_suffix(
            leftover in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..64),
            consumed in 0usize..=64,
        ) {
            let consumed = consumed.min(leftover.len());
            let mut stream = RewindStream::new(leftover.clone(), ());
            stream.set_pos_for_tests(consumed);

            let (inner, unread) = stream.into_parts();

            proptest::prop_assert_eq!(inner, ());
            proptest::prop_assert_eq!(
                unread.as_slice(),
                leftover.get(consumed..).unwrap_or_default(),
            );
        }
    }
}
