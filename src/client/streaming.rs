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
    tracing_helpers::streaming_span,
    tracing_timing::ClientOperation,
    unsolicited::{InboundClassifier, UnsolicitedRouter},
};
use crate::{
    app::Packet,
    message::{DecodeWith, EncodeWith},
    serializer::Serializer,
};

impl<S, T, C> super::WireframeClient<S, T, C>
where
    S: Serializer + Send + Sync,
    T: ClientStream,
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
    /// yielded to the caller. The stream returns `None` once the terminator
    /// is received.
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
    /// # Ok(())
    /// # }
    /// ```
    pub async fn call_streaming<P>(
        &mut self,
        mut request: P,
    ) -> Result<ResponseStream<'_, P, S, T, C>, ClientError>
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

        self.serialize_and_send(&request, timing_start, |config, frame_bytes| {
            let span = streaming_span(config, correlation_id);
            span.record("frame.bytes", frame_bytes);
            span
        })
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
    ///     app::{Envelope, Packet},
    ///     client::{ClientError, UnsolicitedRouter, WireframeClient},
    /// };
    ///
    /// # #[tokio::main]
    /// # async fn main() -> Result<(), ClientError> {
    /// let addr: std::net::SocketAddr = "127.0.0.1:9000".parse().expect("valid address");
    /// let mut client = WireframeClient::builder().connect(addr).await?;
    /// let (mut router, mut notifications) =
    ///     UnsolicitedRouter::<Envelope>::channel(NonZeroUsize::new(8).expect("non-zero"));
    ///
    /// let request = Envelope::new(1, None, vec![]);
    /// let mut stream = client
    ///     .call_streaming_routed::<Envelope, _>(request, &mut router)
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
    ) -> Result<RoutedResponseStream<'a, P, S, T, C, K>, ClientError>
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

        if let Err(err) = router.ensure_ready() {
            let span = streaming_span(&self.tracing_config, correlation_id);
            return Err(self.traced_error(&span, timing_start, err).await);
        }

        self.serialize_and_send(&request, timing_start, |config, frame_bytes| {
            let span = streaming_span(config, correlation_id);
            span.record("frame.bytes", frame_bytes);
            span
        })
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
    /// The returned [`ResponseStream`] validates that every inbound frame
    /// carries the given `correlation_id` and terminates when a frame
    /// satisfying [`Packet::is_stream_terminator`] arrives.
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
    /// let correlation_id = client.send_envelope(request).await?;
    /// let mut stream = client.receive_streaming::<Envelope>(correlation_id);
    ///
    /// while let Some(result) = stream.next().await {
    ///     let frame = result?;
    ///     println!("received frame: {:?}", frame);
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub fn receive_streaming<P>(&mut self, correlation_id: u64) -> ResponseStream<'_, P, S, T, C>
    where
        P: Packet + DecodeWith<S>,
    {
        ResponseStream::new(self, correlation_id)
    }
}
