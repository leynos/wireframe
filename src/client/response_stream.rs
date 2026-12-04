//! Streaming response receivers for consuming multi-frame server responses.
//!
//! [`ResponseStream`] implements [`futures::Stream`] to yield data frames from
//! a `Response::Stream` or `Response::MultiPacket` server response. It
//! validates correlation identifiers on every frame and terminates when the
//! protocol's end-of-stream marker arrives.
//!
//! [`RoutedResponseStream`] is the opt-in variant: it classifies each decoded
//! frame before rejecting it, delivers unsolicited frames to a caller-owned
//! [`UnsolicitedRouter`], and keeps reading until the reply stream terminates.

use std::{
    marker::PhantomData,
    pin::Pin,
    task::{Context, Poll},
};

use futures::Stream;

use super::{ClientError, runtime::ClientStream};
use crate::{app::Packet, message::DecodeWith, serializer::Serializer};

/// One framed read that produced a decoded packet or a failure.
pub(super) struct DecodedFrame<P> {
    /// Encoded size of the frame, retained for the per-frame tracing event.
    pub(super) frame_bytes: usize,
    /// The decoded packet, or the failure that stopped decoding it.
    pub(super) result: Result<P, ClientError>,
}

/// Poll the client's framed transport for one frame and decode it.
///
/// Returns `Poll::Ready(None)` when the peer closed the connection without
/// another frame. The caller decides how that termination is reported, because
/// the legacy and routed streams share the read and decode steps but not their
/// correlation rules.
pub(super) fn poll_decoded_frame<P, S, T, C>(
    client: &mut super::WireframeClient<S, T, C>,
    cx: &mut Context<'_>,
) -> Poll<Option<DecodedFrame<P>>>
where
    P: Packet + DecodeWith<S>,
    S: Serializer + Send + Sync,
    T: ClientStream,
{
    // Framed<T, LengthDelimitedCodec> is Unpin when T: Unpin, which
    // ClientStream guarantees.
    match Pin::new(&mut client.framed).poll_next(cx) {
        Poll::Pending => Poll::Pending,
        Poll::Ready(None) => Poll::Ready(None),
        Poll::Ready(Some(Err(error))) => Poll::Ready(Some(DecodedFrame {
            frame_bytes: 0,
            result: Err(ClientError::from(error)),
        })),
        Poll::Ready(Some(Ok(mut bytes))) => {
            let frame_bytes = bytes.len();
            client.invoke_after_receive_hooks(&mut bytes);
            let result = client
                .serializer
                .deserialize::<P>(&bytes)
                .map(|(packet, _consumed)| packet)
                .map_err(ClientError::decode);
            Poll::Ready(Some(DecodedFrame {
                frame_bytes,
                result,
            }))
        }
    }
}

/// An async stream of typed frames received from a streaming server response.
///
/// Created by [`WireframeClient::call_streaming`](super::WireframeClient::call_streaming)
/// or [`WireframeClient::receive_streaming`](super::WireframeClient::receive_streaming).
///
/// Each call to [`StreamExt::next`](futures::StreamExt::next) reads the next
/// frame from the transport, deserializes it, validates the correlation
/// identifier, and checks for the protocol's end-of-stream terminator. Data
/// frames are yielded as `Ok(packet)`; the terminator is consumed internally
/// and the stream returns `None`.
///
/// Back-pressure propagates naturally through TCP flow control: if the caller
/// reads slowly, the TCP receive buffer fills, which stalls the server's
/// writes and in turn suspends its response stream or channel.
///
/// # Examples
///
/// ```no_run
/// use std::net::SocketAddr;
///
/// use futures::StreamExt;
/// use wireframe::{
///     app::Envelope,
///     client::{ClientError, WireframeClient},
/// };
///
/// # #[tokio::main]
/// # async fn main() -> Result<(), ClientError> {
/// let addr: SocketAddr = "127.0.0.1:9000".parse().expect("valid socket address");
/// let mut client = WireframeClient::builder().connect(addr).await?;
///
/// let request = Envelope::new(1, None, vec![]);
/// let mut stream = client.call_streaming::<Envelope>(request).await?;
///
/// while let Some(result) = stream.next().await {
///     let frame = result?;
///     println!("received frame: {:?}", frame);
/// }
/// // Stream terminated — all frames received.
/// # Ok(())
/// # }
/// ```
pub struct ResponseStream<'a, P, S, T, C>
where
    P: Packet + DecodeWith<S>,
    S: Serializer + Send + Sync,
    T: ClientStream,
{
    /// Exclusive mutable client borrow used to read the next framed response.
    client: &'a mut super::WireframeClient<S, T, C>,
    /// Correlation value every non-terminator frame must carry.
    correlation_id: u64,
    /// Set once the terminator, EOF, decode error, or mismatch is observed.
    terminated: bool,
    /// Number of successfully decoded data frames, excluding the terminator.
    frame_count: usize,
    /// Keeps the packet type at the stream level without storing a value.
    _phantom: PhantomData<fn() -> P>,
}

impl<'a, P, S, T, C> ResponseStream<'a, P, S, T, C>
where
    P: Packet + DecodeWith<S>,
    S: Serializer + Send + Sync,
    T: ClientStream,
{
    /// Create a new streaming response receiver.
    ///
    /// The `correlation_id` is used to validate every inbound frame. Frames
    /// whose correlation identifier does not match are rejected with
    /// [`ClientError::StreamCorrelationMismatch`].
    pub(crate) fn new(
        client: &'a mut super::WireframeClient<S, T, C>,
        correlation_id: u64,
    ) -> Self {
        Self {
            client,
            correlation_id,
            terminated: false,
            frame_count: 0,
            _phantom: PhantomData,
        }
    }

    /// Returns the correlation identifier that frames are validated against.
    #[must_use]
    pub const fn correlation_id(&self) -> u64 { self.correlation_id }

    /// Returns `true` if the stream has received the end-of-stream terminator.
    #[must_use]
    pub const fn is_terminated(&self) -> bool { self.terminated }

    /// Returns the number of data frames received so far.
    #[must_use]
    pub const fn frame_count(&self) -> usize { self.frame_count }

    /// Increment the frame counter and emit a per-frame tracing event for
    /// successfully decoded data frames.
    fn on_frame_received(&mut self, frame_bytes: usize, result: Option<&Result<P, ClientError>>) {
        if let Some(Ok(_)) = result {
            self.frame_count = self.frame_count.saturating_add(1);
            tracing::debug!(
                frame.bytes = frame_bytes,
                stream.frames_received = self.frame_count,
                correlation_id = self.correlation_id,
                "stream frame received"
            );
        }
    }

    /// Validate one decoded packet against the terminator predicate and
    /// expected correlation identifier.
    ///
    /// The legacy branch order is deliberate: a terminator ends the stream
    /// before its identifier is checked, so an uncorrelated `stream_end_frame`
    /// output is handled cleanly.
    fn process_packet(&mut self, packet: P) -> Option<Result<P, ClientError>> {
        if packet.is_stream_terminator() {
            self.terminated = true;
            tracing::debug!(
                stream.frames_total = self.frame_count,
                correlation_id = self.correlation_id,
                "stream terminated"
            );
            return None;
        }

        let received_cid = packet.correlation_id();
        if received_cid != Some(self.correlation_id) {
            self.terminated = true;
            return Some(Err(ClientError::StreamCorrelationMismatch {
                expected: Some(self.correlation_id),
                received: received_cid,
            }));
        }

        Some(Ok(packet))
    }
}

impl<P, S, T, C> Stream for ResponseStream<'_, P, S, T, C>
where
    P: Packet + DecodeWith<S>,
    S: Serializer + Send + Sync,
    T: ClientStream,
{
    type Item = Result<P, ClientError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();

        if this.terminated {
            return Poll::Ready(None);
        }

        match poll_decoded_frame(this.client, cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(None) => {
                this.terminated = true;
                Poll::Ready(Some(Err(ClientError::disconnected())))
            }
            Poll::Ready(Some(DecodedFrame {
                frame_bytes,
                result,
            })) => {
                let outcome = match result {
                    Ok(packet) => this.process_packet(packet),
                    Err(error) => {
                        this.terminated = true;
                        Some(Err(error))
                    }
                };
                this.on_frame_received(frame_bytes, outcome.as_ref());
                Poll::Ready(outcome)
            }
        }
    }
}
