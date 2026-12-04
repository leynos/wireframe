//! Streaming response receiver for consuming multi-frame server responses.
//!
//! [`ResponseStream`] implements [`futures::Stream`] to yield data frames from
//! a `Response::Stream` or `Response::MultiPacket` server response. It
//! validates correlation identifiers on every frame and terminates when the
//! protocol's end-of-stream marker arrives.
//!
//! A terminator may omit the correlation identifier, because the protocol's
//! `stream_end_frame` is not required to stamp one. A terminator that carries
//! a different identifier ends the stream with
//! [`ClientError::StreamCorrelationMismatch`], so a frame meant for another
//! request cannot silently truncate this one.

use std::{
    marker::PhantomData,
    pin::Pin,
    task::{Context, Poll},
};

use futures::Stream;

use super::{ClientCodecConfig, ClientError, runtime::ClientStream};
use crate::{app::Packet, codec::FrameCodec, message::DecodeWith, serializer::Serializer};

/// An async stream of typed frames received from a streaming server response.
///
/// Created by [`WireframeClient::call_streaming`](super::WireframeClient::call_streaming)
/// or [`WireframeClient::receive_streaming`](super::WireframeClient::receive_streaming).
///
/// Each call to [`StreamExt::next`](futures::StreamExt::next) reads the next
/// frame from the transport, deserializes it, validates the correlation
/// identifier, and checks for the protocol's end-of-stream terminator. Data
/// frames are yielded as `Ok(packet)`. A terminator whose identifier is absent
/// or matches the request is consumed internally and the stream returns
/// `None`.
///
/// A terminator that carries a different identifier yields
/// [`ClientError::StreamCorrelationMismatch`] and then ends the stream, so the
/// caller can distinguish a foreign terminator from normal completion.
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
pub struct ResponseStream<'a, P, S, T, C, F = ClientCodecConfig>
where
    P: Packet + DecodeWith<S>,
    S: Serializer + Send + Sync,
    T: ClientStream,
    F: FrameCodec,
{
    /// Exclusive mutable client borrow used to read the next framed response.
    client: &'a mut super::WireframeClient<S, T, C, F>,
    /// Correlation value every data frame must carry, and which a stamped
    /// terminator must match.
    correlation_id: u64,
    /// Set once the terminator, EOF, decode error, or mismatch is observed.
    terminated: bool,
    /// Number of successfully decoded data frames, excluding the terminator.
    frame_count: usize,
    /// Keeps the packet type at the stream level without storing a value.
    _phantom: PhantomData<fn() -> P>,
}

impl<'a, P, S, T, C, F> ResponseStream<'a, P, S, T, C, F>
where
    P: Packet + DecodeWith<S>,
    S: Serializer + Send + Sync,
    T: ClientStream,
    F: FrameCodec,
{
    /// Create a new streaming response receiver.
    ///
    /// The `correlation_id` is used to validate every inbound data frame and
    /// every terminator that carries one. Frames whose correlation identifier
    /// does not match are rejected with
    /// [`ClientError::StreamCorrelationMismatch`].
    ///
    /// A terminator that omits the identifier is accepted and ends the stream
    /// cleanly. Protocols are not required to stamp their end-of-stream
    /// marker, and a prepared server writes the protocol's frame unchanged.
    pub(crate) fn new(
        client: &'a mut super::WireframeClient<S, T, C, F>,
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

    /// Returns `true` once the stream has ended.
    ///
    /// A stream ends on a terminator, a decode or correlation error, or a
    /// disconnect.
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

    /// Deserialize raw bytes and validate the resulting packet against the
    /// terminator predicate and expected correlation identifier.
    fn process_frame(&mut self, bytes: &[u8]) -> Option<Result<P, ClientError>> {
        let (packet, _consumed) = match self.client.serializer.deserialize::<P>(bytes) {
            Ok(result) => result,
            Err(e) => {
                self.terminated = true;
                return Some(Err(ClientError::decode(e)));
            }
        };

        // Terminator detection stays ahead of the data-frame check so that an
        // end-of-stream frame without a per-request correlation stamp is
        // handled cleanly. A stamped terminator must still prove it belongs to
        // this request.
        if packet.is_stream_terminator() {
            return self.finish_on_terminator(packet.correlation_id());
        }

        let received_cid = packet.correlation_id();
        if received_cid != Some(self.correlation_id) {
            return Some(Err(self.terminate_with_mismatch(received_cid)));
        }

        Some(Ok(packet))
    }

    /// Finish the stream on an end-of-stream terminator.
    ///
    /// `None` is the compatibility case: a protocol's `stream_end_frame` is not
    /// required to stamp the marker, and a prepared server writes that frame
    /// unchanged. A terminator stamped for a different request is a protocol
    /// violation. It must not end the stream cleanly, because the caller could
    /// not then tell truncation from normal completion; it ends with
    /// `StreamCorrelationMismatch` instead.
    fn finish_on_terminator(
        &mut self,
        received_cid: Option<u64>,
    ) -> Option<Result<P, ClientError>> {
        if received_cid.is_some_and(|id| id != self.correlation_id) {
            return Some(Err(self.terminate_with_mismatch(received_cid)));
        }

        self.terminated = true;
        tracing::debug!(
            stream.frames_total = self.frame_count,
            correlation_id = self.correlation_id,
            "stream terminated"
        );
        None
    }

    /// Terminate the stream with the error for a frame that belongs to
    /// another request.
    const fn terminate_with_mismatch(&mut self, received: Option<u64>) -> ClientError {
        self.terminated = true;
        ClientError::StreamCorrelationMismatch {
            expected: Some(self.correlation_id),
            received,
        }
    }
}

impl<P, S, T, C, F> Stream for ResponseStream<'_, P, S, T, C, F>
where
    P: Packet + DecodeWith<S>,
    S: Serializer + Send + Sync,
    T: ClientStream,
    F: FrameCodec,
{
    type Item = Result<P, ClientError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();

        if this.terminated {
            return Poll::Ready(None);
        }

        // Poll the underlying Framed transport directly. Framed<T, Codec> is
        // Unpin when T: Unpin, which ClientStream guarantees.
        match Pin::new(&mut this.client.framed).poll_next(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(None) => {
                this.terminated = true;
                Poll::Ready(Some(Err(ClientError::disconnected())))
            }
            Poll::Ready(Some(Err(e))) => {
                this.terminated = true;
                Poll::Ready(Some(Err(ClientError::from(e))))
            }
            Poll::Ready(Some(Ok(frame))) => {
                let mut bytes = F::into_payload_buffer(frame);
                let frame_bytes = bytes.len();
                this.client.invoke_after_receive_hooks(&mut bytes);
                let result = this.process_frame(&bytes);
                this.on_frame_received(frame_bytes, result.as_ref());
                Poll::Ready(result)
            }
        }
    }
}
