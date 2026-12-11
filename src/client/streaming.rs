//! Streaming response methods for the wireframe client.
//!
//! These methods enable consumption of `Response::Stream` and
//! `Response::MultiPacket` server responses by returning a
//! [`ResponseStream`](super::ResponseStream) that yields data frames until the
//! protocol's end-of-stream terminator arrives.

use std::{sync::atomic::Ordering, time::Instant};

use super::{
    ClientError,
    ResponseStream,
    RoutedResponseStream,
    runtime::ClientStream,
    send_pipeline::SendContext,
    tracing_helpers::streaming_span,
    tracing_timing::ClientOperation,
    unsolicited::{InboundClassifier, UnsolicitedRouter},
};
use crate::{
    app::Packet,
    codec::FrameCodec,
    message::{DecodeWith, EncodeWith},
    serializer::Serializer,
};

impl<S, T, C, F> super::WireframeClient<S, T, C, F>
where
    S: Serializer + Send + Sync,
    T: ClientStream,
    F: FrameCodec,
{
    /// Send a request and return a stream of correlated response frames.
    ///
    /// This is the high-level streaming API. It auto-generates a correlation
    /// identifier for the request (if one is not already set), sends the
    /// request, and returns a [`ResponseStream`] that yields data frames
    /// until the server's end-of-stream terminator arrives.
    ///
    /// The terminator frame (identified by
    /// [`Packet::is_stream_terminator`]) is consumed internally and is not
    /// yielded to the caller. A terminator whose identifier is absent or
    /// matches the request ends the stream with `None`.
    ///
    /// Every data frame must carry the request's correlation identifier. A
    /// terminator may omit it, because protocols are not required to stamp
    /// their end-of-stream marker; a terminator carrying a different
    /// identifier yields [`ClientError::StreamCorrelationMismatch`] and then
    /// ends the stream.
    ///
    /// Back-pressure propagates naturally through TCP flow control: if the
    /// caller reads slowly, the server's writes stall.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError`] if the request cannot be serialized or the
    /// transport write fails. Per-frame errors (decode failures, correlation
    /// mismatches, disconnects) are surfaced through the stream's
    /// `Item = Result<P, ClientError>`.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use std::net::SocketAddr;
    ///
    /// use futures::StreamExt;
    /// use wireframe::{
    ///     app::{Packet, PacketParts},
    ///     client::{ClientError, WireframeClient},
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
    /// let addr: SocketAddr = "127.0.0.1:9000".parse().expect("valid socket address");
    /// let mut client = WireframeClient::builder().connect(addr).await?;
    ///
    /// let request = Frame {
    ///     id: 1,
    ///     correlation_id: None,
    /// };
    /// let mut stream = client.call_streaming::<Frame>(request).await?;
    ///
    /// while let Some(result) = stream.next().await {
    ///     let frame = result?;
    ///     println!("received frame: {:?}", frame);
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub async fn call_streaming<P>(
        &mut self,
        mut request: P,
    ) -> Result<ResponseStream<'_, P, S, T, C, F>, ClientError>
    where
        P: Packet + EncodeWith<S> + DecodeWith<S>,
    {
        let existing = request.correlation_id();
        let correlation_id =
            existing.unwrap_or_else(|| self.correlation_counter.fetch_add(1, Ordering::Relaxed));

        if existing.is_none() {
            request.set_correlation_id(Some(correlation_id));
        }

        let timing_start = self
            .tracing_config
            .timing_enabled(ClientOperation::Streaming)
            .then(Instant::now);

        self.serialize_and_send(
            &request,
            SendContext::new(Some(correlation_id), timing_start),
            |config, frame_bytes| {
                let span = streaming_span(config, correlation_id);
                span.record("frame.bytes", frame_bytes);
                span
            },
        )
        .await?;

        Ok(ResponseStream::new(self, correlation_id))
    }

    /// Send a request and return a correlated response stream that routes
    /// unsolicited frames.
    ///
    /// This is the opt-in variant of [`call_streaming`](Self::call_streaming).
    /// Each decoded frame is classified before its correlation identifier is
    /// checked, so a server push with a different or absent identifier does
    /// not end the stream. See
    /// [`RoutedResponseStream`](super::RoutedResponseStream) for the reply and
    /// terminator rules.
    ///
    /// The stream borrows the client and the router exclusively until it is
    /// dropped. Frames already delivered to the sink remain available on its
    /// receiver; unread frames stay on the connection. Close and reconnect
    /// after abandoning a stream before its terminator.
    ///
    /// # Sink failures
    ///
    /// A full or closed sink retains the rejected packet and ends the stream
    /// with [`ClientError::UnsolicitedSink`]. The connection is then unsafe for
    /// pooled reuse. Recover the packet with
    /// [`UnsolicitedRouter::take_rejected`] before another routed operation.
    /// If a packet is already retained, this method returns
    /// [`UnsolicitedSinkError::RejectedPending`](super::UnsolicitedSinkError::RejectedPending)
    /// without sending the request.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError`] if the request cannot be serialized, the
    /// transport write fails, or a rejected packet is still retained. Per-frame
    /// failures, including sink failures, are surfaced through the stream's
    /// `Item = Result<P, ClientError>`.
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
    pub async fn call_streaming_routed<'a, P, K>(
        &'a mut self,
        mut request: P,
        router: &'a mut UnsolicitedRouter<P, K>,
    ) -> Result<RoutedResponseStream<'a, P, S, T, C, F, K>, ClientError>
    where
        P: Packet + EncodeWith<S> + DecodeWith<S>,
        K: InboundClassifier<P>,
    {
        let existing = request.correlation_id();
        let correlation_id =
            existing.unwrap_or_else(|| self.correlation_counter.fetch_add(1, Ordering::Relaxed));

        if existing.is_none() {
            request.set_correlation_id(Some(correlation_id));
        }

        let timing_start = self
            .tracing_config
            .timing_enabled(ClientOperation::Streaming)
            .then(Instant::now);

        if let Err(err) = router.ensure_ready(correlation_id) {
            let span = streaming_span(&self.tracing_config, correlation_id);
            return Err(self.traced_error(&span, timing_start, err).await);
        }

        self.serialize_and_send(
            &request,
            SendContext::new(Some(correlation_id), timing_start),
            |config, frame_bytes| {
                let span = streaming_span(config, correlation_id);
                span.record("frame.bytes", frame_bytes);
                span
            },
        )
        .await?;

        Ok(RoutedResponseStream::new(self, router, correlation_id))
    }

    /// Return a stream of correlated response frames for a previously sent
    /// request.
    ///
    /// This is the lower-level streaming API for cases where the caller has
    /// already sent the request via [`send_envelope`](Self::send_envelope)
    /// or [`send`](Self::send) and knows the correlation identifier.
    ///
    /// The returned [`ResponseStream`] validates that every inbound data frame
    /// carries the given `correlation_id` and terminates when a frame
    /// satisfying [`Packet::is_stream_terminator`] arrives.
    ///
    /// A terminator without a correlation identifier ends the stream cleanly.
    /// One stamped for a different request yields
    /// [`ClientError::StreamCorrelationMismatch`], so a foreign terminator
    /// cannot look like normal completion.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use std::net::SocketAddr;
    ///
    /// use futures::StreamExt;
    /// use wireframe::{
    ///     app::{Packet, PacketParts},
    ///     client::{ClientError, WireframeClient},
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
    /// let addr: SocketAddr = "127.0.0.1:9000".parse().expect("valid socket address");
    /// let mut client = WireframeClient::builder().connect(addr).await?;
    ///
    /// let request = Frame {
    ///     id: 1,
    ///     correlation_id: None,
    /// };
    /// let correlation_id = client.send_envelope(request).await?;
    /// let mut stream = client.receive_streaming::<Frame>(correlation_id);
    ///
    /// while let Some(result) = stream.next().await {
    ///     let frame = result?;
    ///     println!("received frame: {:?}", frame);
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub fn receive_streaming<P>(&mut self, correlation_id: u64) -> ResponseStream<'_, P, S, T, C, F>
    where
        P: Packet + DecodeWith<S>,
    {
        ResponseStream::new(self, correlation_id)
    }
}
