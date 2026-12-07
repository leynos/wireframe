//! Shared tracing and error-hook helpers for client operations.
//!
//! The messaging, streaming, routed, and send paths all report operation
//! outcomes through the same span-timing and error-hook steps. Keeping them in
//! one module lets every path share the behaviour without widening the
//! messaging module.

use std::time::Instant;

use super::{
    ClientError,
    ClientHookError,
    FrameOrigin,
    WireframeClient,
    hooks::FrameInfo,
    runtime::ClientStream,
    tracing_helpers::emit_timing_event,
};
use crate::{codec::FrameCodec, serializer::Serializer};

impl<S, T, C, F> WireframeClient<S, T, C, F>
where
    S: Serializer + Send + Sync,
    T: ClientStream,
    F: FrameCodec,
{
    /// Invoke the error hook if one is registered.
    pub(crate) async fn invoke_error_hook(&self, error: &ClientError) {
        if let Some(ref handler) = self.on_error {
            handler(error).await;
        }
    }

    /// Record a span result, emit timing, invoke the error hook, and return
    /// the error for early-return paths.
    pub(crate) async fn traced_error(
        &self,
        span: &tracing::Span,
        timing_start: Option<Instant>,
        err: ClientError,
    ) -> ClientError {
        span.record("result", "err");
        emit_timing_event(timing_start);
        self.invoke_error_hook(&err).await;
        err
    }

    /// Record a successful span result and emit timing.
    pub(crate) fn traced_ok(span: &tracing::Span, timing_start: Option<Instant>) {
        span.record("result", "ok");
        emit_timing_event(timing_start);
    }

    /// Run the outbound request-hook chain in registration order.
    ///
    /// Legacy and contextual hooks share one chain, so the order they were
    /// registered is preserved across both forms. The connection state is
    /// passed to contextual hooks by mutable reference.
    pub(crate) fn invoke_outbound_hooks(
        &mut self,
        bytes: &mut Vec<u8>,
        origin: FrameOrigin,
        correlation_id: Option<u64>,
    ) -> Result<(), ClientHookError> {
        super::hooks::dispatch_outbound_hooks(
            &self.request_hooks.before_send,
            bytes,
            FrameInfo::new(origin, correlation_id),
            self.connection_state.as_mut(),
        )
    }

    /// Run the inbound request-hook chain in registration order.
    ///
    /// Legacy and contextual hooks share one chain, so the order they were
    /// registered is preserved across both forms. The connection state is
    /// passed to contextual hooks by mutable reference.
    pub(crate) fn invoke_inbound_hooks(
        &mut self,
        bytes: &mut bytes::BytesMut,
        origin: FrameOrigin,
        correlation_id: Option<u64>,
    ) -> Result<(), ClientHookError> {
        super::hooks::dispatch_inbound_hooks(
            &self.request_hooks.after_receive,
            bytes,
            FrameInfo::new(origin, correlation_id),
            self.connection_state.as_mut(),
        )
    }
}
