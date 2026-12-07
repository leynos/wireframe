//! Streaming response receiver that routes unsolicited frames.
//!
//! [`RoutedResponseStream`] shares its framed read and decode steps with
//! [`super::ResponseStream`] but classifies each packet before rejecting it
//! for a correlation mismatch. Frames that no reply claims are delivered to a
//! caller-owned [`UnsolicitedRouter`] instead of ending the stream.

use std::{
    pin::Pin,
    task::{Context, Poll},
};

use futures::Stream;

use super::{
    ClientError,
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
        }
    }

    /// Returns the correlation identifier that reply frames are validated
    /// against.
    #[must_use]
    pub const fn correlation_id(&self) -> u64 { self.correlation_id }

    /// Returns `true` once the stream has terminated for any reason.
    #[must_use]
    pub const fn is_terminated(&self) -> bool { self.terminated }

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

        match self.router.route(packet, self.correlation_id) {
            Ok(Some(reply)) => RoutedStep::Reply(reply, frame_bytes),
            Ok(None) => RoutedStep::Continue,
            Err(error) => RoutedStep::Failed(error),
        }
    }

    /// Apply the routed reply rules to one frame classified as a reply.
    fn poll_reply(
        &mut self,
        packet: P,
        frame_bytes: usize,
    ) -> Poll<Option<Result<P, ClientError>>> {
        if packet.is_stream_terminator() {
            // #833: a terminator may end only this response. An absent
            // identifier is allowed because `stream_end_frame` has no
            // per-request correlation to stamp; a different identifier is not.
            if let Some(received) = packet.correlation_id()
                && received != self.correlation_id
            {
                self.terminated = true;
                return Poll::Ready(Some(Err(ClientError::StreamCorrelationMismatch {
                    expected: Some(self.correlation_id),
                    received: Some(received),
                })));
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
            self.terminated = true;
            return Poll::Ready(Some(Err(ClientError::StreamCorrelationMismatch {
                expected: Some(self.correlation_id),
                received: received_cid,
            })));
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
                    this.terminated = true;
                    return Poll::Ready(Some(Err(ClientError::disconnected())));
                }
                RoutedStep::Continue => consumed = consumed.saturating_add(1),
                RoutedStep::Reply(reply, frame_bytes) => {
                    return this.poll_reply(reply, frame_bytes);
                }
                RoutedStep::Failed(error) => {
                    this.terminated = true;
                    return Poll::Ready(Some(Err(error)));
                }
            }
        }
    }
}
