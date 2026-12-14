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

pub use crate::{NoProtocolError, WireframeError};
use crate::{
    close::CloseMode,
    response_follow_up_stream::{FollowUpStreamState, next_follow_up_frame},
};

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
    /// Only a reply that completes owes follow-ups. A reply that fails writes
    /// none, and one abandoned by shutdown or the peer's idle grace stops at
    /// the point it was abandoned. A failed reply still reports its protocol
    /// error and still runs the completion hook, exactly as it would without
    /// follow-ups; an abandoned write suppresses the hook because the
    /// connection is closing.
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
    /// A reply after which the server closes the connection.
    ///
    /// The server delivers `reply` exactly as it would on its own, then closes
    /// the handler's connection with `mode`. The close follows the delivery
    /// however it ended, except that a transport error ends the connection by
    /// itself. The close is a normal completion:
    /// it is neither logged nor counted as an error. Build one with
    /// [`Response::close_after`].
    ///
    /// Only a server connection can honour the close. A
    /// [`ConnectionActor`](crate::connection::ConnectionActor) driven directly
    /// delivers the reply and leaves the connection to its caller.
    CloseAfter {
        /// Reply written before the connection closes.
        reply: Box<Self>,
        /// How the connection is closed once the reply has been written.
        mode: CloseMode,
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
            Self::CloseAfter { reply, mode } => f
                .debug_struct("CloseAfter")
                .field("reply", reply)
                .field("mode", mode)
                .finish(),
        }
    }
}

impl<F, E> Response<F, E> {
    /// Close the connection once this response has been written.
    ///
    /// A handler ends its own connection by returning the result: the peer
    /// reads the reply and then the end of the stream. With
    /// [`CloseMode::Graceful`], frames already queued on the connection's push
    /// lanes are written before it closes; with [`CloseMode::Immediate`] the
    /// connection closes as soon as the reply has been written.
    ///
    /// A graceful deadline runs from the moment the handler returns this
    /// response and the route service publishes it, so it bounds the reply as
    /// well as the drain behind it, and it also bounds middleware that runs
    /// after the handler returns. A streamed
    /// reply still being written when the deadline passes is abandoned, and
    /// the connection closes at once. If middleware delivers a different
    /// response that asks for an immediate close, the first route call's
    /// graceful deadline still bounds that delivery; the immediate close then
    /// applies behind it.
    ///
    /// The close travels with the response itself, so a handler that returns
    /// it still closes its connection when that response is delivered. The
    /// connection also attaches a deferred close slot to every route call,
    /// which lets it see the close while post-handler middleware still runs
    /// and bound that middleware by the deadline. Middleware that rebuilds a
    /// request with
    /// [`ServiceRequest::new`](crate::middleware::ServiceRequest::new) must
    /// copy the slot with
    /// [`ServiceRequest::carry_close_from`](crate::middleware::ServiceRequest::carry_close_from),
    /// or forward the original request. Without the slot the close is applied
    /// only when the response is delivered, a middleware that replaces the
    /// response drops it, and the route service logs a warning. A close on a
    /// response the middleware builds itself is unaffected.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use wireframe::{close::CloseMode, response::Response};
    ///
    /// let goodbye: Response<u8> =
    ///     Response::Single(1).close_after(CloseMode::graceful(Duration::from_secs(5)));
    /// assert!(matches!(goodbye, Response::CloseAfter { .. }));
    /// ```
    #[must_use]
    pub fn close_after(self, mode: CloseMode) -> Self {
        Self::CloseAfter {
            reply: Box::new(self),
            mode,
        }
    }

    /// The close this response asks for, if any.
    ///
    /// Nested requests collapse to one: the outermost mode is the one the
    /// handler applied last, so it wins. This is the non-consuming twin of
    /// [`Self::split_close`].
    ///
    /// Follow-up wrappers are traversed, so a close composed either way round
    /// — `reply.close_after(mode).with_follow_ups(frames)` or
    /// `reply.with_follow_ups(frames).close_after(mode)` — is still visible to
    /// the connection's deferred close slot. A handler's close must survive
    /// middleware that replaces the response, and the slot is the only place
    /// that sees it before the deferred body is taken.
    #[must_use]
    pub(crate) const fn close_mode(&self) -> Option<CloseMode> {
        match self {
            Self::CloseAfter { mode, .. } => Some(*mode),
            Self::WithFollowUps { reply, .. } => reply.close_mode(),
            _ => None,
        }
    }

    /// Separate the reply from the close it asks for, if any.
    ///
    /// Nested requests collapse to one: the outermost mode is the one the
    /// handler applied last, so it wins.
    #[cfg(test)]
    pub(crate) fn split_close(self) -> (Self, Option<CloseMode>) {
        let mut response = self;
        let mut close = None;
        while let Self::CloseAfter { reply, mode } = response {
            close.get_or_insert(mode);
            response = *reply;
        }
        (response, close)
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
    /// stream. `Response::CloseAfter` yields its reply's frames; the close it
    /// asked for is dropped, because a frame stream has no connection.
    ///
    /// # Flattening a composition loses its correlation distinction
    ///
    /// A [`Response::WithFollowUps`] yields its reply frames followed by its
    /// follow-ups, all as plain frames. The stream carries no record of which
    /// item was a reply and which was a follow-up, so installing the flattened
    /// stream as [`Response::Stream`] erases the distinction: when the request
    /// has a correlation identifier, that identifier is stamped onto every
    /// item, including the former follow-ups, and the stream terminator
    /// follows them instead of separating them from the reply. Without a
    /// request identifier, each item keeps the identifier it already carries,
    /// but the terminator still follows the former follow-ups. Use the
    /// composition itself, rather than `into_stream`, when the follow-ups must
    /// keep their own identifiers.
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
            // A stream of frames cannot carry the close, so only the reply
            // survives the conversion.
            Self::CloseAfter { reply, .. } => reply.into_stream(),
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
#[path = "response_tests.rs"]
mod tests;

#[cfg(all(test, not(loom)))]
#[path = "response_follow_ups_tests.rs"]
mod follow_up_tests;
