//! Shared client send pipeline helpers.
//!
//! This module centralizes the common serialize, request-hook, framed-send,
//! timing, and error-hook flow used by the client's send APIs.

use std::time::Instant;

use futures::SinkExt;
use tracing::{Instrument, Span};

use super::{
    ClientError,
    FrameOrigin,
    WireframeClient,
    runtime::ClientStream,
    tracing_config::TracingConfig,
};
use crate::{codec::FrameCodec, message::EncodeWith, serializer::Serializer};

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

impl<S, T, C, F> WireframeClient<S, T, C, F>
where
    S: Serializer + Send + Sync,
    T: ClientStream,
    F: FrameCodec,
{
    /// Serialize a value, run outbound hooks, and send the resulting frame.
    ///
    /// The context carries the correlation identifier the caller stamped on
    /// the request, when the caller has one, and the optional timing start.
    /// Plain `send` has no identifier; the envelope and streaming APIs pass
    /// the value they generated. A contextual hook rejection returns
    /// [`ClientError::HookRejected`] before any frame is framed or written.
    pub(crate) async fn serialize_and_send<M, SpanFn>(
        &mut self,
        value: &M,
        context: SendContext,
        span_for_frame: SpanFn,
    ) -> Result<(), ClientError>
    where
        M: EncodeWith<S>,
        SpanFn: FnOnce(&TracingConfig, usize) -> Span,
    {
        let SendContext {
            correlation_id,
            timing_start,
        } = context;
        let mut bytes = match self.serializer.serialize(value) {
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

        if let Err(source) =
            self.invoke_outbound_hooks(&mut bytes, FrameOrigin::Request, correlation_id)
        {
            let err = ClientError::HookRejected {
                origin: FrameOrigin::Request,
                connection_reusable: self.connection_state.is_none(),
                source,
            };
            super::tracing_helpers::emit_timing_event(timing_start);
            self.invoke_error_hook(&err).await;
            return Err(err);
        }
        let span = span_for_frame(&self.tracing_config, bytes.len());
        let send_result = async {
            // Go through the counter's hand-off rather than `Bytes::from`, so
            // the client path reports a relocation the same way the server's
            // `encode_message_frame` does instead of bypassing the guard.
            let payload = crate::benchmark_counters::bytes_from_vec(bytes);
            let result = self.framed.send(self.codec.wrap_payload(payload)).await;
            super::tracing_helpers::emit_timing_event(timing_start);
            result
        }
        .instrument(span)
        .await;

        if let Err(e) = send_result {
            let err = ClientError::from(e);
            self.invoke_error_hook(&err).await;
            return Err(err);
        }

        Ok(())
    }
}
