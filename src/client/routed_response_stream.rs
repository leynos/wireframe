//! Streaming response receiver that routes unsolicited frames.
//!
//! [`RoutedResponseStream`] shares its framed read and decode steps with
//! [`super::ResponseStream`] but classifies each packet before rejecting it
//! for a correlation mismatch. Frames that no reply claims are delivered to a
//! caller-owned [`UnsolicitedRouter`] instead of ending the stream.

use std::{
    future::Future,
    pin::Pin,
    task::{Context, Poll},
};

use futures::Stream;

use super::{
    ClientError,
    ClientErrorHandler,
    framed_frame::poll_decoded_frame,
    runtime::ClientStream,
    unsolicited::{CorrelationClassifier, InboundClassifier, UnsolicitedRouter},
};
use crate::{app::Packet, codec::FrameCodec, message::DecodeWith, serializer::Serializer};

/// Bound on frames a routed stream consumes within one `poll_next` call.
///
/// Routing a sustained push stream must not monopolize the executor. After
/// this many consumed frames the stream wakes itself and yields, so the
/// runtime can poll other tasks before the stream resumes.
pub(crate) const MAX_ROUTED_FRAMES_PER_POLL: usize = 64;

/// A streaming response receiver that routes unsolicited frames.
///
/// Created by
/// [`WireframeClient::call_streaming_routed`](super::WireframeClient::call_streaming_routed).
/// Each decoded frame is classified before its correlation identifier is
/// checked:
///
/// - [`InboundClass::Reply`](super::InboundClass::Reply) frames follow the reply rules and are
///   yielded, or end the stream when they are terminators;
/// - [`InboundClass::Unsolicited`](super::InboundClass::Unsolicited) frames are delivered to the
///   router's bounded sink and the stream keeps reading; and
/// - [`InboundClass::Ignore`](super::InboundClass::Ignore) frames are consumed and the stream keeps
///   reading.
///
/// The stream borrows both the client and the router exclusively. Dropping it
/// releases both borrows but does not drain unread frames; a later operation
/// can encounter them, so close and reconnect after abandoning a stream before
/// its terminator.
///
/// # Reply terminator correlation
///
/// A reply terminator with the in-flight identifier or no identifier ends the
/// stream cleanly. A reply terminator carrying a different identifier yields
/// [`ClientError::StreamCorrelationMismatch`] and terminates the stream, so it
/// cannot end the wrong response. Non-terminator replies must carry
/// `Some(expected)`. Terminator handling applies only to frames the classifier
/// returns as [`InboundClass::Reply`](super::InboundClass::Reply); a custom
/// classifier that classifies a terminator as unsolicited or ignored keeps the
/// stream waiting, as documented on
/// [`InboundClassifier`](super::InboundClassifier).
///
/// # Error notification
///
/// A decode error, correlation mismatch, hook rejection, sink failure, I/O
/// error, or EOF terminates the stream. The terminal error is yielded only
/// after the registered `on_error` handler completes; dropping the stream
/// before then cancels the notification.
///
/// # Examples
///
/// ```no_run
/// use std::num::NonZeroUsize;
///
/// use futures::StreamExt;
/// use wireframe::{
///     app::{Packet, PacketParts},
///     client::{ClientError, UnsolicitedRouter, WireframeClient},
///     correlation::CorrelatableFrame,
/// };
///
/// // A frame whose id 0 marks the end of the stream.
/// #[derive(bincode::BorrowDecode, bincode::Encode, Debug)]
/// struct Frame {
///     id: u32,
///     correlation_id: Option<u64>,
/// }
///
/// impl CorrelatableFrame for Frame {
///     fn correlation_id(&self) -> Option<u64> { self.correlation_id }
///
///     fn set_correlation_id(&mut self, id: Option<u64>) { self.correlation_id = id; }
/// }
///
/// impl Packet for Frame {
///     fn id(&self) -> u32 { self.id }
///
///     fn into_parts(self) -> PacketParts {
///         PacketParts::new(self.id, self.correlation_id, Vec::new())
///     }
///
///     fn from_parts(parts: PacketParts) -> Self {
///         Self {
///             id: parts.id(),
///             correlation_id: parts.correlation_id(),
///         }
///     }
///
///     fn is_stream_terminator(&self) -> bool { self.id == 0 }
/// }
///
/// # #[tokio::main]
/// # async fn main() -> Result<(), ClientError> {
/// let addr: std::net::SocketAddr = "127.0.0.1:9000".parse().expect("valid address");
/// let mut client = WireframeClient::builder().connect(addr).await?;
/// let (mut router, mut notifications) =
///     UnsolicitedRouter::<Frame>::channel(NonZeroUsize::new(8).expect("non-zero"));
///
/// let request = Frame {
///     id: 1,
///     correlation_id: None,
/// };
/// let mut stream = client
///     .call_streaming_routed::<Frame, _>(request, &mut router)
///     .await?;
/// while let Some(frame) = stream.next().await {
///     println!("reply frame {}", frame?.id());
/// }
///
/// while let Ok(notification) = notifications.try_recv() {
///     println!("notification {}", notification.id());
/// }
/// # Ok(())
/// # }
/// ```
pub struct RoutedResponseStream<'a, P, S, T, C, F, K = CorrelationClassifier>
where
    P: Packet + DecodeWith<S>,
    S: Serializer + Send + Sync,
    T: ClientStream,
    F: FrameCodec,
    K: InboundClassifier<P>,
{
    /// Exclusive mutable client borrow used to read the next framed response.
    client: &'a mut super::WireframeClient<S, T, C, F>,
    /// Caller-owned classifier and sink for frames the reply does not claim.
    router: &'a mut UnsolicitedRouter<P, K>,
    /// Correlation value every non-terminator reply must carry.
    correlation_id: u64,
    /// Set once the terminator, EOF, decode error, mismatch, or sink failure is
    /// observed.
    terminated: bool,
    /// Number of successfully decoded reply data frames, excluding terminators.
    frame_count: usize,
    /// Terminal error waiting for its error-hook notification to complete.
    ///
    /// The stream yields the error once this future resolves, so `on_error`
    /// has run by the time the caller observes the failure. Dropping the
    /// stream before the future resolves cancels the notification.
    pending_error: Option<Pin<Box<dyn Future<Output = ClientError> + Send>>>,
}

impl<'a, P, S, T, C, F, K> RoutedResponseStream<'a, P, S, T, C, F, K>
where
    P: Packet + DecodeWith<S>,
    S: Serializer + Send + Sync,
    T: ClientStream,
    F: FrameCodec,
    K: InboundClassifier<P>,
{
    /// Create a routed streaming response receiver.
    pub(crate) const fn new(
        client: &'a mut super::WireframeClient<S, T, C, F>,
        router: &'a mut UnsolicitedRouter<P, K>,
        correlation_id: u64,
    ) -> Self {
        Self {
            client,
            router,
            correlation_id,
            terminated: false,
            frame_count: 0,
            pending_error: None,
        }
    }

    /// Returns the correlation identifier that reply frames are validated
    /// against.
    #[must_use]
    pub const fn correlation_id(&self) -> u64 { self.correlation_id }

    /// Returns `true` once the stream has ended and any terminal error has
    /// been delivered.
    ///
    /// A stream ends on a terminator, a decode or correlation error, a sink
    /// failure, or a disconnect. While a terminal error is waiting for its
    /// error-hook notification to complete, this returns `false`, so a guard
    /// loop cannot exit before the error is yielded.
    #[must_use]
    pub const fn is_terminated(&self) -> bool { self.terminated && self.pending_error.is_none() }

    /// Returns the number of reply data frames received so far.
    #[must_use]
    pub const fn frame_count(&self) -> usize { self.frame_count }

    /// Read and classify one frame without yielding it.
    fn poll_step(&mut self, cx: &mut Context<'_>) -> RoutedStep<P> {
        let decoded = match poll_decoded_frame(self.client, cx, self.correlation_id) {
            Poll::Pending => return RoutedStep::Pending,
            Poll::Ready(None) => return RoutedStep::Disconnected,
            Poll::Ready(Some(decoded)) => decoded,
        };
        let frame_bytes = decoded.frame_bytes;
        let packet = match decoded.result {
            Ok(packet) => packet,
            Err(error) => return RoutedStep::Failed(error),
        };

        match self.router.route(packet, self.correlation_id, frame_bytes) {
            Ok(Some(reply)) => RoutedStep::Reply(reply, frame_bytes),
            Ok(None) => RoutedStep::Continue,
            Err(error) => RoutedStep::Failed(error),
        }
    }

    /// Arm the error-hook notification for a terminal error.
    ///
    /// The stream stops polling the transport immediately. The returned error
    /// is held by the future and yielded only after `on_error` completes, so
    /// the caller observes the failure after the handler has seen it.
    fn terminate_with_error(&mut self, error: ClientError) {
        self.terminated = true;
        let handler: Option<ClientErrorHandler> = self.client.on_error.clone();
        self.pending_error = Some(Box::pin(async move {
            if let Some(notify) = handler {
                notify(&error).await;
            }
            error
        }));
    }

    /// Poll the pending terminal notification, if one is armed.
    fn poll_pending_error(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Option<Poll<Option<Result<P, ClientError>>>> {
        let poll = {
            let pending = self.pending_error.as_mut()?;
            pending.as_mut().poll(cx)
        };
        match poll {
            Poll::Pending => Some(Poll::Pending),
            Poll::Ready(error) => {
                self.pending_error = None;
                Some(Poll::Ready(Some(Err(error))))
            }
        }
    }

    /// Poll the terminal notification and fall back to end-of-stream.
    ///
    /// Reaching this method without an armed notification would mean a
    /// terminal path forgot to call [`terminate_with_error`](Self::terminate_with_error);
    /// ending the stream is the safe outcome because no error can be yielded
    /// twice.
    fn poll_after_termination(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<P, ClientError>>> {
        self.poll_pending_error(cx)
            .unwrap_or_else(|| Poll::Ready(None))
    }

    /// Apply the routed reply rules to one frame classified as a reply.
    fn poll_reply(
        &mut self,
        packet: P,
        frame_bytes: usize,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<P, ClientError>>> {
        if packet.is_stream_terminator() {
            // #833: a terminator may end only this response. An absent
            // identifier is allowed because `stream_end_frame` has no
            // per-request correlation to stamp; a different identifier is not.
            if let Some(received) = packet.correlation_id()
                && received != self.correlation_id
            {
                self.terminate_with_error(ClientError::StreamCorrelationMismatch {
                    expected: Some(self.correlation_id),
                    received: Some(received),
                });
                return self.poll_after_termination(cx);
            }
            self.terminated = true;
            tracing::debug!(
                stream.frames_total = self.frame_count,
                correlation_id = self.correlation_id,
                "routed stream terminated"
            );
            return Poll::Ready(None);
        }

        let received_cid = packet.correlation_id();
        if received_cid != Some(self.correlation_id) {
            self.terminate_with_error(ClientError::StreamCorrelationMismatch {
                expected: Some(self.correlation_id),
                received: received_cid,
            });
            return self.poll_after_termination(cx);
        }

        self.frame_count = self.frame_count.saturating_add(1);
        tracing::debug!(
            frame.bytes = frame_bytes,
            stream.frames_received = self.frame_count,
            correlation_id = self.correlation_id,
            "routed stream frame received"
        );
        Poll::Ready(Some(Ok(packet)))
    }
}

/// Outcome of one routed-stream read step.
enum RoutedStep<P> {
    /// No frame is ready from the transport.
    Pending,
    /// The peer closed the connection.
    Disconnected,
    /// The frame was consumed; the stream keeps reading.
    Continue,
    /// A reply frame was decoded and classified as the reply.
    Reply(P, usize),
    /// The stream must fail with this error.
    Failed(ClientError),
}

impl<P, S, T, C, F, K> Stream for RoutedResponseStream<'_, P, S, T, C, F, K>
where
    P: Packet + DecodeWith<S>,
    S: Serializer + Send + Sync,
    T: ClientStream,
    F: FrameCodec,
    K: InboundClassifier<P>,
{
    type Item = Result<P, ClientError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();

        // A terminal error is yielded once its error-hook notification has
        // completed, even though the transport is no longer polled.
        if let Some(result) = this.poll_pending_error(cx) {
            return result;
        }
        if this.terminated {
            return Poll::Ready(None);
        }

        let mut consumed = 0usize;
        loop {
            if consumed >= MAX_ROUTED_FRAMES_PER_POLL {
                // Bounded work per poll: let the executor run other tasks
                // before this stream resumes draining the same burst.
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }

            match this.poll_step(cx) {
                RoutedStep::Pending => return Poll::Pending,
                RoutedStep::Disconnected => {
                    this.terminate_with_error(ClientError::disconnected());
                    return this.poll_after_termination(cx);
                }
                RoutedStep::Continue => consumed = consumed.saturating_add(1),
                RoutedStep::Reply(reply, frame_bytes) => {
                    return this.poll_reply(reply, frame_bytes, cx);
                }
                RoutedStep::Failed(error) => {
                    this.terminate_with_error(error);
                    return this.poll_after_termination(cx);
                }
            }
        }
    }
}
