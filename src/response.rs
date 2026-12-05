//! Response and error types for handler outputs.
//!
//! `Response` lets handlers return single frames, multiple frames, multi-packet
//! channels or a stream of frames, optionally followed by frames written after
//! the reply. `WireframeError` distinguishes transport errors from protocol
//! errors when streaming.
//!
//! # Examples
//!
//! ```
//! use futures::{StreamExt, stream};
//! use wireframe::response::Response;
//!
//! # type Frame = u8;
//! # type Error = ();
//! # fn make_frame(n: u8) -> Frame { n }
//!
//! // A single frame response
//! let single: Response<Frame, Error> = Response::Single(make_frame(1));
//!
//! // A vector of pre-built frames
//! let multiple: Response<Frame, Error> = Response::Vec(vec![make_frame(1), make_frame(2)]);
//!
//! // A streamed series of frames
//! let frames = stream::iter(vec![Ok(make_frame(1)), Ok(make_frame(2))])
//!     .map(|r: Result<Frame, Error>| r.map_err(wireframe::WireframeError::from));
//! let streamed: Response<Frame, Error> = Response::Stream(Box::pin(frames));
//!
//! // No-content response
//! let empty: Response<Frame, Error> = Response::Empty;
//! ```

use std::pin::Pin;

use futures::{Stream, StreamExt, stream};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

use crate::response_follow_up_stream::{FollowUpStreamState, next_follow_up_frame};
pub use crate::{NoProtocolError, WireframeError};

/// A type alias for a type-erased, dynamically dispatched stream of frames.
///
/// Each yielded item is a `Result` containing either a frame `F` or a
/// [`WireframeError`] describing why the stream failed.
pub type FrameStream<F, E = NoProtocolError> =
    Pin<Box<dyn Stream<Item = Result<F, WireframeError<E>>> + Send + 'static>>;

/// Represents the full response to a request.
pub enum Response<F, E = NoProtocolError> {
    /// A single frame reply.
    Single(F),
    /// An optimized list of frames.
    Vec(Vec<F>),
    /// A potentially unbounded stream of frames.
    Stream(FrameStream<F, E>),
    /// Frames delivered through a channel.
    ///
    /// # Usage and lifecycle
    ///
    /// `MultiPacket` wraps a [`tokio::sync::mpsc::Receiver`] that yields frames
    /// (`F`) sent from another task. The receiver should be polled until it
    /// returns `None`, signalling the channel has closed and no more frames will
    /// be sent. Frames are yielded in send order.
    /// Back-pressure follows the channel's capacity: senders await when it is
    /// full. Multiple senders may be cloned from the original `Sender`.
    /// The stream ends once all senders are dropped and `recv` returns
    /// `None`.
    ///
    /// # Resource management
    ///
    /// To avoid resource leaks or deadlocks:
    /// - Drop the sender once all frames are sent.
    /// - Poll the receiver to completion, consuming all frames.
    /// - Drop the receiver to cancel outstanding sends; subsequent sends fail.
    /// - If the sender is dropped early, the receiver yields `None` and no further frames will
    ///   arrive.
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use tokio::sync::mpsc;
    /// use wireframe::response::Response;
    ///
    /// async fn demo() {
    ///     let (tx, rx) = mpsc::channel(1);
    ///     tx.send(1u8).await.expect("send");
    ///     drop(tx); // close sender
    ///     if let Response::MultiPacket(mut rx) = Response::<u8, ()>::MultiPacket(rx) {
    ///         while let Some(f) = rx.recv().await {
    ///             assert_eq!(f, 1);
    ///         }
    ///     }
    /// }
    /// ```
    MultiPacket(mpsc::Receiver<F>),
    /// A response with no frames.
    Empty,
    /// A reply followed by frames written after it.
    ///
    /// `reply` is delivered exactly like the response it wraps, including the
    /// request's correlation identifier. `follow_ups` are written after the
    /// reply and, for a streamed reply, after its protocol terminator. Each
    /// follow-up keeps the correlation identifier it already carries,
    /// including none; the request's identifier is never stamped onto it.
    ///
    /// This is the supported way for one handler to emit a correlated reply
    /// and then uncorrelated notifications on its own connection, as protocols
    /// such as Hotline require. Ordinary pushes to the connection's push
    /// queues remain unordered relative to the reply; see
    /// [`Response::with_follow_ups`].
    ///
    /// Middleware that returns a fresh
    /// [`ServiceResponse`](crate::middleware::ServiceResponse) discards the
    /// composition along with the rest of the deferred body.
    ///
    /// Each follow-up is written as one application frame, so the codec's
    /// maximum frame length and the `before_send` hook's size rules apply
    /// exactly as they do to a reply frame; a frame the codec rejects ends the
    /// connection.
    WithFollowUps {
        /// The reply, delivered first.
        reply: Box<Self>,
        /// Frames written after the reply, in order.
        follow_ups: Vec<F>,
    },
}

impl<F: std::fmt::Debug, E> std::fmt::Debug for Response<F, E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Single(frame) => f.debug_tuple("Single").field(frame).finish(),
            Self::Vec(v) => f.debug_tuple("Vec").field(v).finish(),
            Self::Stream(_) => f.write_str("Stream(..)"),
            Self::MultiPacket(_) => f.write_str("MultiPacket(..)"),
            Self::Empty => f.write_str("Empty"),
            Self::WithFollowUps { reply, follow_ups } => f
                .debug_struct("WithFollowUps")
                .field("reply", reply)
                .field("follow_ups", follow_ups)
                .finish(),
        }
    }
}

impl<F, E> Response<F, E> {
    /// Append frames to be written after this response.
    ///
    /// The follow-ups are delivered in the order given, after the reply and
    /// after any protocol stream terminator the reply owes. They are encoded,
    /// fragmented and passed through the protocol `before_send` hook exactly
    /// like a reply frame, but they keep the correlation identifier each one
    /// already carries; the request identifier is not stamped onto them.
    ///
    /// Any iterator of frames is accepted, so an array, a `Vec`, or a lazily
    /// produced sequence all compose the same way. Calling this on a response
    /// that already carries follow-ups appends to that list rather than nesting
    /// a second composition, so repeated calls preserve call order.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::response::Response;
    ///
    /// # type Frame = u8;
    /// # type Error = ();
    /// let response: Response<Frame, Error> = Response::Single(1).with_follow_ups([2, 3]);
    /// // `2` and `3` are written after the reply `1`.
    /// # let _ = response;
    /// ```
    #[must_use]
    pub fn with_follow_ups(self, follow_ups: impl IntoIterator<Item = F>) -> Self {
        let frames: Vec<F> = follow_ups.into_iter().collect();
        match self {
            Self::WithFollowUps {
                reply,
                follow_ups: mut existing,
            } => {
                existing.extend(frames);
                Self::WithFollowUps {
                    reply,
                    follow_ups: existing,
                }
            }
            reply => Self::WithFollowUps {
                reply: Box::new(reply),
                follow_ups: frames,
            },
        }
    }

    /// Split this response into its reply and the frames owed after it.
    ///
    /// Nested compositions are flattened in delivery order: follow-ups
    /// attached to an inner reply precede those attached to the composition
    /// around it. The returned reply is never a [`Response::WithFollowUps`].
    pub(crate) fn into_reply_and_follow_ups(self) -> (Self, Vec<F>) {
        match self {
            Self::WithFollowUps { reply, follow_ups } => {
                let (flattened_reply, mut inner) = reply.into_reply_and_follow_ups();
                inner.extend(follow_ups);
                (flattened_reply, inner)
            }
            reply => (reply, Vec::new()),
        }
    }
}

impl<F, E> From<F> for Response<F, E> {
    fn from(f: F) -> Self { Self::Single(f) }
}

impl<F, E> From<Vec<F>> for Response<F, E> {
    fn from(v: Vec<F>) -> Self { Self::Vec(v) }
}

impl<F: Send + 'static, E: Send + 'static> Response<F, E> {
    /// Construct a bounded channel and wrap its receiver in a
    /// `Response::MultiPacket`.
    ///
    /// Returns the sending half of the channel alongside the response so a
    /// handler can spawn background tasks that stream frames. The channel is
    /// bounded: once `capacity` frames are buffered, additional `send`
    /// operations await until the connection actor drains the queue.
    ///
    /// # Panics
    ///
    /// Panics if `capacity` is zero. This mirrors the behaviour of
    /// [`tokio::sync::mpsc::channel`].
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use tokio::spawn;
    /// use wireframe::response::Response;
    ///
    /// async fn stream_frames() -> (tokio::sync::mpsc::Sender<u8>, Response<u8>) {
    ///     let (sender, response) = Response::with_channel(8);
    ///
    ///     let mut producer = sender.clone();
    ///     spawn(async move {
    ///         for frame in 0..3u8 {
    ///             if producer.send(frame).await.is_err() {
    ///                 return;
    ///             }
    ///         }
    ///
    ///         drop(producer);
    ///     });
    ///
    ///     (sender, response)
    /// }
    /// ```
    #[must_use]
    pub fn with_channel(capacity: usize) -> (mpsc::Sender<F>, Self) {
        let (sender, receiver) = mpsc::channel(capacity);
        (sender, Self::MultiPacket(receiver))
    }

    /// Convert this response into a stream of frames.
    ///
    /// `Response::Vec` with no frames and `Response::Empty` produce an empty
    /// stream.
    ///
    /// # Flattening a composition loses its correlation distinction
    ///
    /// A [`Response::WithFollowUps`] yields its reply frames followed by its
    /// follow-ups, all as plain frames. The stream carries no record of which
    /// item was a reply and which was a follow-up, so installing the flattened
    /// stream as [`Response::Stream`] erases the distinction: the request's
    /// correlation identifier is stamped onto every item, including the former
    /// follow-ups, and the stream terminator follows them instead of
    /// separating them from the reply. Use the composition itself, rather than
    /// `into_stream`, when the follow-ups must keep their own identifiers.
    ///
    /// # Examples
    ///
    /// ```
    /// use futures::TryStreamExt;
    /// use wireframe::response::Response;
    ///
    /// # async fn demo() {
    /// let (tx, rx) = tokio::sync::mpsc::channel(1);
    /// tx.send(1u8).await.expect("send");
    /// drop(tx);
    /// let resp: Response<u8, ()> = Response::MultiPacket(rx);
    /// let frames: Vec<u8> = resp
    ///     .into_stream()
    ///     .try_collect()
    ///     .await
    ///     .expect("stream error");
    /// assert_eq!(frames, vec![1]);
    /// # }
    /// ```
    pub fn into_stream(self) -> FrameStream<F, E> {
        match self {
            Self::Single(f) => stream::once(async move { Ok::<F, WireframeError<E>>(f) }).boxed(),
            Self::Vec(frames) => stream::iter(frames.into_iter().map(Ok)).boxed(),
            Self::Stream(s) => s,
            Self::MultiPacket(rx) => ReceiverStream::new(rx).map(Ok).boxed(),
            Self::Empty => stream::empty().boxed(),
            Self::WithFollowUps { reply, follow_ups } => stream::unfold(
                FollowUpStreamState::Reply {
                    stream: reply.into_stream(),
                    follow_ups,
                },
                next_follow_up_frame::<F, E>,
            )
            .boxed(),
        }
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    //! Coverage for bounded response channels and stream conversions.

    use rstest::{fixture, rstest};
    use tokio::sync::mpsc::{self, error::TrySendError};

    use super::*;

    #[fixture]
    fn single_capacity_channel() -> (mpsc::Sender<u8>, Response<u8, ()>) {
        Response::with_channel(1)
    }

    #[rstest]
    #[tokio::test]
    async fn with_channel_streams_frames_and_respects_capacity(
        single_capacity_channel: (mpsc::Sender<u8>, Response<u8, ()>),
    ) {
        let (sender, response) = single_capacity_channel;
        let Response::MultiPacket(mut rx) = response else {
            panic!("with_channel did not return a MultiPacket response");
        };

        sender.send(1).await.expect("send first frame");
        assert!(
            matches!(sender.try_send(2), Err(TrySendError::Full(2))),
            "assertion failed: matches!(sender.try_send(2), Err(TrySendError::Full(2)))"
        );

        assert_eq!(
            rx.recv().await,
            Some(1),
            "rx.recv().await should equal Some(1)"
        );

        sender
            .send(3)
            .await
            .expect("send follow-up frame after draining");
        drop(sender);

        assert_eq!(
            rx.recv().await,
            Some(3),
            "rx.recv().await should equal Some(3)"
        );
        assert_eq!(rx.recv().await, None, "rx.recv().await should equal None");
    }

    #[rstest]
    #[tokio::test]
    async fn with_channel_sender_errors_when_receiver_dropped(
        single_capacity_channel: (mpsc::Sender<u8>, Response<u8, ()>),
    ) {
        let (sender, response) = single_capacity_channel;
        drop(response);

        assert!(
            matches!(sender.try_send(7), Err(TrySendError::Closed(7))),
            "assertion failed: matches!(sender.try_send(7), Err(TrySendError::Closed(7)))"
        );
    }

    #[rstest]
    #[tokio::test]
    async fn with_channel_receiver_detects_sender_drop(
        single_capacity_channel: (mpsc::Sender<u8>, Response<u8, ()>),
    ) {
        let (sender, response) = single_capacity_channel;
        let Response::MultiPacket(mut rx) = response else {
            panic!("with_channel did not return a MultiPacket response");
        };

        drop(sender);

        assert_eq!(rx.recv().await, None, "rx.recv().await should equal None");
    }
}

#[cfg(all(test, not(loom)))]
#[path = "response_follow_ups_tests.rs"]
mod follow_up_tests;
