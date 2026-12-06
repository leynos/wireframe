//! Streaming response receiver for consuming multi-frame server responses.
//!
//! [`ResponseStream`] implements [`futures::Stream`] to yield data frames from
//! a `Response::Stream` or `Response::MultiPacket` server response. It
//! validates correlation identifiers on every frame and terminates when the
//! protocol's end-of-stream marker arrives.

use std::{
    future::Future,
    marker::PhantomData,
    pin::Pin,
    task::{Context, Poll},
};

use bytes::BytesMut;
use futures::Stream;

use super::{
    ClientCodecConfig,
    ClientError,
    ClientErrorHandler,
    FrameOrigin,
    runtime::ClientStream,
};
use crate::{app::Packet, codec::FrameCodec, message::DecodeWith, serializer::Serializer};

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
/// # Error notification
///
/// A decode error, correlation mismatch, hook rejection, I/O error, or EOF
/// terminates the stream. The terminal error is yielded only after the
/// registered `on_error` handler completes; dropping the stream before then
/// cancels the notification. A
/// [`StreamingResponseExt::typed_with`](super::StreamingResponseExt::typed_with)
/// mapper error is raised outside this stream and does not invoke the handler.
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
    /// Correlation value every non-terminator frame must carry.
    correlation_id: u64,
    /// Set once the terminator, EOF, decode error, or mismatch is observed.
    terminated: bool,
    /// Number of successfully decoded data frames, excluding the terminator.
    frame_count: usize,
    /// Terminal error waiting for its error-hook notification to complete.
    ///
    /// The stream yields the error once this future resolves, so `on_error`
    /// has run by the time the caller observes the failure. Dropping the
    /// stream before the future resolves cancels the notification.
    pending_error: Option<Pin<Box<dyn Future<Output = ClientError> + Send>>>,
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
    /// The `correlation_id` is used to validate every inbound frame. Frames
    /// whose correlation identifier does not match are rejected with
    /// [`ClientError::StreamCorrelationMismatch`].
    pub(crate) fn new(
        client: &'a mut super::WireframeClient<S, T, C, F>,
        correlation_id: u64,
    ) -> Self {
        Self {
            client,
            correlation_id,
            terminated: false,
            frame_count: 0,
            pending_error: None,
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

    /// Handle one inbound stream frame, including hooks and terminal errors.
    fn handle_stream_bytes(
        &mut self,
        mut bytes: BytesMut,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<P, ClientError>>> {
        let frame_bytes = bytes.len();
        let origin = FrameOrigin::StreamResponse;
        if let Err(source) =
            self.client
                .invoke_inbound_hooks(&mut bytes, origin, Some(self.correlation_id))
        {
            self.terminate_with_error(ClientError::HookRejected {
                origin,
                connection_reusable: false,
                source,
            });
            return self.poll_after_termination(cx);
        }

        let result = self.process_frame(&bytes);
        self.on_frame_received(frame_bytes, result.as_ref());
        match result {
            Some(Err(error)) => {
                self.terminate_with_error(error);
                self.poll_after_termination(cx)
            }
            Some(Ok(packet)) => Poll::Ready(Some(Ok(packet))),
            None => Poll::Ready(None),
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

        // Check terminator before correlation so that end-of-stream frames
        // without a per-request correlation stamp are handled cleanly.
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

        // A terminal error is yielded once its error-hook notification has
        // completed, even though the transport is no longer polled.
        if let Some(result) = this.poll_pending_error(cx) {
            return result;
        }
        if this.terminated {
            return Poll::Ready(None);
        }

        // Poll the underlying Framed transport directly. Framed<T, Codec> is
        // Unpin when T: Unpin, which ClientStream guarantees.
        match Pin::new(&mut this.client.framed).poll_next(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(None) => {
                this.terminate_with_error(ClientError::disconnected());
                this.poll_after_termination(cx)
            }
            Poll::Ready(Some(Err(e))) => {
                this.terminate_with_error(ClientError::from(e));
                this.poll_after_termination(cx)
            }
            Poll::Ready(Some(Ok(frame))) => {
                this.handle_stream_bytes(F::into_payload_buffer(frame), cx)
            }
        }
    }
}
