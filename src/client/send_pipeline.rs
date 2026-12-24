//! Shared client send pipeline helpers.
//!
//! This module centralizes the common serialize, request-hook, framed-send,
//! timing, and error-hook flow used by the client's send APIs. When transport
//! fragmentation is enabled, one logical message becomes several frames; the
//! same hooks run on each of them, matching the server's per-fragment hook
//! behaviour.

use std::{error::Error, time::Instant};

use futures::SinkExt;
use tracing::{Instrument, Span};

#[cfg(test)]
use super::payload_observer;
use super::{
    ClientError,
    FrameOrigin,
    WireframeClient,
    runtime::ClientStream,
    tracing_config::TracingConfig,
};
use crate::{
    app::Envelope,
    codec::FrameCodec,
    fragment::{encode_fragment_payload, shared::SharedFragment},
    message::EncodeWith,
    serializer::Serializer,
};

/// Context for one outbound request frame.
pub(crate) struct SendContext {
    /// Correlation identifier the caller stamped on the request, when known.
    pub(crate) correlation_id: Option<u64>,
    /// Optional timing start for the operation.
    pub(crate) timing_start: Option<Instant>,
}

impl SendContext {
    /// Build the context for one outbound request.
    pub(crate) const fn new(correlation_id: Option<u64>, timing_start: Option<Instant>) -> Self {
        Self {
            correlation_id,
            timing_start,
        }
    }
}

/// One frame write together with the span its timing event belongs to.
///
/// The span is retained because the operation-level timing event is emitted
/// after the write future completes; entering the last written frame's span
/// keeps the event attributed to the operation, as it was before fragmentation
/// could produce more than one frame.
struct FrameWrite {
    /// Span created by the write path, absent when it failed before a span
    /// existed.
    span: Option<Span>,
    /// Outcome of running the hooks and writing the frame.
    result: Result<(), ClientError>,
}

impl<S, T, C, F> WireframeClient<S, T, C, F>
where
    S: Serializer + Send + Sync,
    T: ClientStream,
    F: FrameCodec,
{
    /// Serialize a value, run outbound hooks, and send the resulting frame.
    ///
    /// With transport fragmentation enabled, the serialized message is decoded
    /// into an envelope and split into fragments, each of which is hooked,
    /// framed, and written in order. A message that fits in one frame is sent
    /// unchanged, byte for byte.
    pub(crate) async fn serialize_and_send<M, SpanFn>(
        &mut self,
        value: &M,
        context: SendContext,
        mut span_for_frame: SpanFn,
    ) -> Result<(), ClientError>
    where
        M: EncodeWith<S>,
        SpanFn: FnMut(&TracingConfig, usize) -> Span,
    {
        let SendContext {
            correlation_id,
            timing_start,
        } = context;
        let bytes = match self.serializer.serialize(value) {
            Ok(bytes) => bytes,
            Err(e) => {
                let err = ClientError::Serialize(e);
                super::tracing_helpers::emit_timing_event(timing_start);
                self.invoke_error_hook(&err).await;
                return Err(err);
            }
        };

        // Count the materialization at the client boundary as well, because a
        // client send does not pass through `encode_message_frame`. Hooks run
        // afterwards, so a mutation enlarges the buffer without being counted
        // as a serializer copy.
        crate::benchmark_counters::record_serialized(bytes.len());

        let written = if self.assembly.has_fragmentation() {
            self.send_fragmented(bytes, correlation_id, &mut span_for_frame)
                .await
        } else {
            self.send_unfragmented(bytes, correlation_id, span_for_frame)
                .await
        };

        // One timing event and one error notification cover the whole
        // operation, however many frames it took. The event is emitted inside
        // the last written frame's span so the operation remains traceable. A
        // preparation failure before any span exists is reported unspanned,
        // matching the pre-fragmentation hook-rejection path.
        match written.span {
            Some(span) => {
                let _entered = span.enter();
                super::tracing_helpers::emit_timing_event(timing_start);
            }
            None => super::tracing_helpers::emit_timing_event(timing_start),
        }
        if let Err(ref err) = written.result {
            self.invoke_error_hook(err).await;
        }
        written.result
    }

    /// Run hooks and write one complete frame.
    async fn send_unfragmented<SpanFn>(
        &mut self,
        mut bytes: Vec<u8>,
        correlation_id: Option<u64>,
        span_for_frame: SpanFn,
    ) -> FrameWrite
    where
        SpanFn: FnOnce(&TracingConfig, usize) -> Span,
    {
        if let Err(source) =
            self.invoke_outbound_hooks(&mut bytes, FrameOrigin::Request, correlation_id)
        {
            return FrameWrite {
                span: None,
                result: Err(ClientError::HookRejected {
                    origin: FrameOrigin::Request,
                    source,
                }),
            };
        }
        self.write_frame(bytes, span_for_frame).await
    }

    /// Write one already-hooked serialized frame.
    async fn write_frame<SpanFn>(&mut self, bytes: Vec<u8>, span_for_frame: SpanFn) -> FrameWrite
    where
        SpanFn: FnOnce(&TracingConfig, usize) -> Span,
    {
        let span = span_for_frame(&self.tracing_config, bytes.len());
        let event_span = span.clone();
        let result = async {
            // Go through the counter's hand-off rather than `Bytes::from`, so
            // the client path reports a relocation the same way the server's
            // `encode_message_frame` does instead of bypassing the guard.
            let payload = crate::benchmark_counters::bytes_from_vec(bytes);
            self.framed.send(self.codec.wrap_payload(payload)).await
        }
        .instrument(span)
        .await
        .map_err(ClientError::from);
        FrameWrite {
            span: Some(event_span),
            result,
        }
    }

    /// Encode one transport fragment as a server-compatible envelope.
    fn encode_fragment(
        &self,
        fragment: &SharedFragment,
        message: &FragmentMessage,
    ) -> Result<Vec<u8>, Box<dyn Error + Send + Sync>> {
        let encoded = encode_fragment_payload(fragment.header(), fragment.payload_bytes())?;
        let fragment_envelope =
            Envelope::new(message.route, message.packet_correlation_id, encoded);
        self.assembly
            .encode_envelope(&self.serializer, &fragment_envelope)
            .map_err(|err| Box::new(err) as Box<dyn Error + Send + Sync>)
    }

    /// Fragment a serialized message and write every fragment in order.
    ///
    /// Once a frame has been written, any later preparation failure is reported
    /// as [`ClientError::PartialWrite`]: the peer may have received a prefix of
    /// the request, so the exchange is neither retried nor reused.
    async fn send_fragmented<SpanFn>(
        &mut self,
        bytes: Vec<u8>,
        correlation_id: Option<u64>,
        span_for_frame: &mut SpanFn,
    ) -> FrameWrite
    where
        SpanFn: FnMut(&TracingConfig, usize) -> Span,
    {
        let packet = match self.assembly.decode_outbound(&self.serializer, &bytes) {
            Ok(packet) => packet,
            Err(err) => {
                return FrameWrite {
                    span: None,
                    result: Err(err),
                };
            }
        };
        #[cfg(test)]
        payload_observer::notify(packet.payload());
        let fragments = match self.assembly.fragment_outbound(&packet) {
            Ok(Some(fragments)) => fragments,
            Ok(None) => {
                drop(packet);
                return self
                    .send_unfragmented(bytes, correlation_id, span_for_frame)
                    .await;
            }
            Err(err) => {
                return FrameWrite {
                    span: None,
                    result: Err(err),
                };
            }
        };

        let mut last_span = None;
        let mut message = FragmentMessage {
            route: packet.route(),
            packet_correlation_id: packet.correlation_id(),
            hook_correlation_id: correlation_id,
            frames_sent: 0,
        };
        drop(packet);
        for fragment in &fragments {
            match self.send_fragment(fragment, &message, span_for_frame).await {
                Ok(span) => {
                    last_span = span;
                    message.frames_sent = message.frames_sent.saturating_add(1);
                }
                Err((span, error)) => {
                    return FrameWrite {
                        span: span.or(last_span),
                        result: Err(error),
                    };
                }
            }
        }
        drop(fragments);

        FrameWrite {
            span: last_span,
            result: Ok(()),
        }
    }

    /// Encode, hook, and write one transport fragment.
    ///
    /// Returns the frame's span on success. On failure the span is returned
    /// with the classified error so the caller can retain it for the timing
    /// event.
    async fn send_fragment<SpanFn>(
        &mut self,
        fragment: &SharedFragment,
        message: &FragmentMessage,
        span_for_frame: &mut SpanFn,
    ) -> Result<Option<Span>, (Option<Span>, ClientError)>
    where
        SpanFn: FnMut(&TracingConfig, usize) -> Span,
    {
        let mut fragment_bytes = self
            .encode_fragment(fragment, message)
            .map_err(|err| (None, partial_write(err, message.frames_sent)))?;
        crate::benchmark_counters::record_serialized(fragment_bytes.len());

        if let Err(source) = self.invoke_outbound_hooks(
            &mut fragment_bytes,
            FrameOrigin::Request,
            message.hook_correlation_id,
        ) {
            return Err((
                None,
                ClientError::HookRejected {
                    origin: FrameOrigin::Request,
                    source,
                },
            ));
        }
        let written = self.write_frame(fragment_bytes, span_for_frame).await;
        match written.result {
            Ok(()) => Ok(written.span),
            Err(err) => Err((written.span, classify_write_error(err, message.frames_sent))),
        }
    }
}

/// Classify a failed fragment write when earlier fragments already reached the
/// peer.
///
/// The first frame's transport error keeps its original classification. After
/// that, the request has been partially written, so the typed partial-write
/// error carries the frame count for diagnostics and recycling.
pub(crate) fn classify_write_error(error: ClientError, frames_sent: u64) -> ClientError {
    if frames_sent == 0 {
        return error;
    }
    ClientError::PartialWrite {
        frames_sent,
        source: Box::new(error),
    }
}

/// One outbound logical message being fragmented.
///
/// Route and packet correlation travel separately from the request hook
/// correlation so the shared packet owner can be dropped before encoding and
/// per-frame hooks run.
struct FragmentMessage {
    /// Application route or packet identifier copied from the owner.
    route: u32,
    /// Correlation value carried by the packet frames.
    packet_correlation_id: Option<u64>,
    /// Correlation identifier stamped on the request, when known.
    hook_correlation_id: Option<u64>,
    /// Fragments of this message already written.
    frames_sent: u64,
}

/// Wrap a post-first-frame preparation failure in [`ClientError::PartialWrite`].
///
/// A failure before any frame was written keeps its original classification:
/// nothing reached the peer, so the connection is still safe to reuse.
fn partial_write(error: Box<dyn Error + Send + Sync>, frames_sent: u64) -> ClientError {
    if frames_sent == 0 {
        return ClientError::FragmentPrepare(error);
    }
    ClientError::PartialWrite {
        frames_sent,
        source: error,
    }
}
