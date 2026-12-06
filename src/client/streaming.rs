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
    runtime::ClientStream,
    send_pipeline::SendContext,
    tracing_helpers::streaming_span,
    tracing_timing::ClientOperation,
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
    pub fn receive_streaming<P>(&mut self, correlation_id: u64) -> ResponseStream<'_, P, S, T, C, F>
    where
        P: Packet + DecodeWith<S>,
    {
        ResponseStream::new(self, correlation_id)
    }
}
