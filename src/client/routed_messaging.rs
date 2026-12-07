//! Correlation-aware client calls that route unsolicited frames.
//!
//! This module complements the strict messaging API with the opt-in
//! [`WireframeClient::call_correlated_routed`] operation. The existing
//! `call_correlated` keeps its strict single-frame behaviour; a caller that
//! expects server-initiated traffic supplies an
//! [`UnsolicitedRouter`](super::UnsolicitedRouter) and receives matching frames
//! as the reply while everything else is classified and delivered or consumed.

use std::time::Instant;

use tracing::Instrument;

use super::{
    ClientError,
    runtime::ClientStream,
    tracing_helpers::{call_correlated_span, emit_timing_event},
    tracing_timing::ClientOperation,
    unsolicited::{InboundClassifier, UnsolicitedRouter},
};
use crate::{
    app::Packet,
    codec::FrameCodec,
    message::{DecodeWith, EncodeWith},
    serializer::Serializer,
};

/// Span and timing state shared by the routed-call helpers.
struct OperationTrace<'a> {
    /// Span the operation records its result on.
    span: &'a tracing::Span,
    /// Start of the timed operation, when timing is enabled.
    timing_start: Option<Instant>,
}

impl<S, T, C, F> super::WireframeClient<S, T, C, F>
where
    S: Serializer + Send + Sync,
    T: ClientStream,
    F: FrameCodec,
{
    /// Send an envelope and await its correlated reply while routing
    /// unsolicited inbound frames to a caller-owned sink.
    ///
    /// This is the opt-in variant of
    /// [`call_correlated`](Self::call_correlated). Each decoded inbound frame
    /// is classified before its correlation identifier is checked:
    ///
    /// - [`InboundClass::Reply`](super::InboundClass::Reply) frames are validated against the
    ///   request's correlation identifier and returned;
    /// - [`InboundClass::Unsolicited`](super::InboundClass::Unsolicited) frames are delivered to
    ///   the router's bounded sink and the call keeps waiting; and
    /// - [`InboundClass::Ignore`](super::InboundClass::Ignore) frames are consumed and the call
    ///   keeps waiting.
    ///
    /// A reply classified as a reply but carrying a different correlation
    /// identifier still returns [`ClientError::CorrelationMismatch`], so a
    /// protocol-specific classifier cannot silently accept the wrong reply.
    ///
    /// # Sink failures
    ///
    /// The sink uses a fail-fast overflow policy. When it is full or closed,
    /// the rejected packet is retained by the router, the connection is marked
    /// unsafe for pooled reuse, and this method returns
    /// [`ClientError::UnsolicitedSink`]. Recover the packet with
    /// [`UnsolicitedRouter::take_rejected`] before starting another routed
    /// operation. If a packet is already retained, this method returns
    /// [`UnsolicitedSinkError::RejectedPending`](super::UnsolicitedSinkError::RejectedPending)
    /// without sending the request.
    ///
    /// # Cancellation and reuse
    ///
    /// Dropping the returned future cancels only the wait. The request may
    /// already be on the wire, and its reply or a late unsolicited frame stays
    /// unread on the connection. Frames already delivered to the sink remain
    /// there. Reusing the connection after cancellation is undefined by this
    /// API; close it and reconnect unless the protocol guarantees a reply can
    /// never arrive.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::CorrelationMismatch`] when the reply carries the
    /// wrong identifier, [`ClientError::UnsolicitedSink`] when the sink refuses
    /// a frame, and other [`ClientError`] variants for serialization, decode,
    /// or transport failures.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use std::num::NonZeroUsize;
    ///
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
    /// let request = Envelope::new(1, None, vec![1, 2, 3]);
    /// let response = client.call_correlated_routed(request, &mut router).await?;
    /// assert_eq!(response.id(), 1);
    ///
    /// while let Ok(notification) = notifications.try_recv() {
    ///     println!("notification {}", notification.id());
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub async fn call_correlated_routed<P, K>(
        &mut self,
        request: P,
        router: &mut UnsolicitedRouter<P, K>,
    ) -> Result<P, ClientError>
    where
        P: Packet + EncodeWith<S> + DecodeWith<S>,
        K: InboundClassifier<P>,
    {
        let span = call_correlated_span(&self.tracing_config);
        let timing_start = self
            .tracing_config
            .timing_enabled(ClientOperation::Call)
            .then(Instant::now);

        let trace = OperationTrace {
            span: &span,
            timing_start,
        };
        self.call_correlated_routed_inner(request, router, &trace)
            .instrument(span.clone())
            .await
    }

    /// Run the routed call within an active span.
    async fn call_correlated_routed_inner<P, K>(
        &mut self,
        mut request: P,
        router: &mut UnsolicitedRouter<P, K>,
        trace: &OperationTrace<'_>,
    ) -> Result<P, ClientError>
    where
        P: Packet + EncodeWith<S> + DecodeWith<S>,
        K: InboundClassifier<P>,
    {
        let existing = request.correlation_id();
        let expected_id = existing.unwrap_or_else(|| self.next_correlation_id());
        if existing.is_none() {
            request.set_correlation_id(Some(expected_id));
        }
        if let Err(err) = router.ensure_ready(expected_id) {
            return Err(self.traced_error(trace.span, trace.timing_start, err).await);
        }

        let correlation_id = match self.send_envelope(request).await {
            Ok(id) => id,
            Err(err) => {
                // Error hook already invoked by send_envelope.
                trace.span.record("result", "err");
                emit_timing_event(trace.timing_start);
                return Err(err);
            }
        };
        trace.span.record("correlation_id", correlation_id);

        loop {
            if let Some(reply) = self
                .next_routed_reply(router, correlation_id, trace)
                .await?
            {
                Self::traced_ok(trace.span, trace.timing_start);
                return Ok(reply);
            }
            // A custom `ClientStream` may always have a frame ready and never
            // report `Pending`, so yield explicitly after each consumed frame.
            tokio::task::yield_now().await;
        }
    }

    /// Receive packets until one is the reply, routing or ignoring the rest.
    ///
    /// Returns `Ok(None)` after consuming a frame that was not the reply.
    async fn next_routed_reply<P, K>(
        &mut self,
        router: &mut UnsolicitedRouter<P, K>,
        correlation_id: u64,
        trace: &OperationTrace<'_>,
    ) -> Result<Option<P>, ClientError>
    where
        P: Packet + DecodeWith<S>,
        K: InboundClassifier<P>,
    {
        let (response, frame_bytes) = match self.receive_internal().await {
            Ok(response) => response,
            Err(err) => {
                // Error hook already invoked by receive_internal.
                trace.span.record("result", "err");
                emit_timing_event(trace.timing_start);
                return Err(err);
            }
        };

        match router.route(response, correlation_id, frame_bytes) {
            Ok(Some(packet)) => match Self::require_matching_reply(packet, correlation_id) {
                Ok(reply) => Ok(Some(reply)),
                Err(err) => Err(self.traced_error(trace.span, trace.timing_start, err).await),
            },
            Ok(None) => Ok(None),
            Err(err) => Err(self.traced_error(trace.span, trace.timing_start, err).await),
        }
    }

    /// Require a reply-classified packet to carry the in-flight identifier.
    fn require_matching_reply<P>(reply: P, correlation_id: u64) -> Result<P, ClientError>
    where
        P: Packet,
    {
        let received = reply.correlation_id();
        if received == Some(correlation_id) {
            Ok(reply)
        } else {
            Err(ClientError::CorrelationMismatch {
                expected: Some(correlation_id),
                received,
            })
        }
    }
}
