//! Request hook methods for `WireframeClientBuilder`.

use std::sync::Arc;

use super::WireframeClientBuilder;
use crate::{
    client::{
        ClientHookError,
        InboundFrameContext,
        OutboundFrameContext,
        hooks::{InboundHookEntry, OutboundHookEntry},
    },
    serializer::Serializer,
};

impl<S, P, C, F, T> WireframeClientBuilder<S, P, C, F, T>
where
    S: Serializer + Send + Sync,
{
    /// Register a hook invoked after serialization, before each frame is sent.
    ///
    /// Multiple hooks may be registered; they execute in registration order.
    /// Each hook receives a mutable reference to the serialized bytes, allowing
    /// inspection or modification (e.g., prepending an authentication token,
    /// incrementing a metrics counter).
    ///
    /// This legacy form cannot fail and cannot see connection state. Use
    /// [`try_before_send`](Self::try_before_send) when a frame must be
    /// rejected or the hook must read the state produced by
    /// `on_connection_setup`.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::{
    ///     Arc,
    ///     atomic::{AtomicUsize, Ordering},
    /// };
    ///
    /// use wireframe::client::WireframeClientBuilder;
    ///
    /// let counter = Arc::new(AtomicUsize::new(0));
    /// let count = counter.clone();
    /// let builder = WireframeClientBuilder::new().before_send(move |_bytes: &mut Vec<u8>| {
    ///     count.fetch_add(1, Ordering::Relaxed);
    /// });
    /// let _ = builder;
    /// ```
    #[must_use]
    pub fn before_send<H>(mut self, f: H) -> Self
    where
        H: Fn(&mut Vec<u8>) + Send + Sync + 'static,
    {
        self.request_hooks
            .before_send
            .push(OutboundHookEntry::Legacy(Arc::new(f)));
        self
    }

    /// Register a hook invoked after each frame is read, before
    /// deserialization.
    ///
    /// Multiple hooks may be registered; they execute in registration order.
    /// Each hook receives a mutable reference to the raw frame bytes, allowing
    /// inspection or modification before the deserializer processes them.
    ///
    /// This legacy form cannot fail and cannot see connection state. Use
    /// [`try_after_receive`](Self::try_after_receive) when a frame must be
    /// rejected or the hook must read the state produced by
    /// `on_connection_setup`.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::{
    ///     Arc,
    ///     atomic::{AtomicUsize, Ordering},
    /// };
    ///
    /// use wireframe::client::WireframeClientBuilder;
    ///
    /// let counter = Arc::new(AtomicUsize::new(0));
    /// let count = counter.clone();
    /// let builder =
    ///     WireframeClientBuilder::new().after_receive(move |_bytes: &mut bytes::BytesMut| {
    ///         count.fetch_add(1, Ordering::Relaxed);
    ///     });
    /// let _ = builder;
    /// ```
    #[must_use]
    pub fn after_receive<H>(mut self, f: H) -> Self
    where
        H: Fn(&mut bytes::BytesMut) + Send + Sync + 'static,
    {
        self.request_hooks
            .after_receive
            .push(InboundHookEntry::Legacy(Arc::new(f)));
        self
    }

    /// Register a fallible, context-aware outbound hook.
    ///
    /// The hook runs after serialization and before framing for every request
    /// frame and for every `send_streaming` chunk. It receives an
    /// [`OutboundFrameContext`] carrying the frame origin, any known
    /// correlation identifier, the payload, and the connection state produced
    /// by `on_connection_setup`.
    ///
    /// Returning [`ClientHookError`] rejects the frame. The caller receives
    /// `ClientError::HookRejected`, and the error hook runs once before the
    /// rejection is returned. The connection must not be reused afterwards:
    /// an earlier hook may have changed connection state, or state captured
    /// in its closure, that the peer has not seen. A pooled client recycles
    /// the socket; a direct client is not closed automatically, so its caller
    /// must close and reconnect before sending again. Reconnecting does not
    /// reset state captured in a hook closure.
    ///
    /// Hooks execute in registration order, interleaved with legacy
    /// [`before_send`](Self::before_send) hooks. Registering a setup handler
    /// after a contextual hook drops the contextual hook, because its state
    /// type no longer matches; legacy hooks are kept.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::client::{ClientHookError, WireframeClientBuilder};
    ///
    /// let builder = WireframeClientBuilder::new().try_before_send(|ctx| {
    ///     if ctx.payload().is_empty() {
    ///         return Err(ClientHookError::new("empty requests are not allowed"));
    ///     }
    ///     ctx.payload_vec_mut().push(0xff);
    ///     Ok(())
    /// });
    /// let _ = builder;
    /// ```
    #[must_use]
    pub fn try_before_send<H>(mut self, f: H) -> Self
    where
        H: for<'ctx, 'payload> Fn(
                &'ctx mut OutboundFrameContext<'payload, C>,
            ) -> Result<(), ClientHookError>
            + Send
            + Sync
            + 'static,
    {
        self.request_hooks
            .before_send
            .push(OutboundHookEntry::Contextual(Arc::new(f)));
        self
    }

    /// Register a fallible, context-aware inbound hook.
    ///
    /// The hook runs after a frame is read and before deserialization. It
    /// receives an [`InboundFrameContext`] carrying the frame origin, the
    /// expected correlation identifier when one is known, the payload, and the
    /// connection state produced by `on_connection_setup`.
    ///
    /// Returning [`ClientHookError`] rejects the frame. Ordinary `receive` and
    /// `call` rejections surface as `ClientError::HookRejected` after the error
    /// hook runs. The connection must not be reused afterwards, because the
    /// frame was consumed: a pooled client recycles the socket, while a direct
    /// client's caller must close and reconnect. A rejection inside
    /// `ResponseStream` is yielded as the stream's terminal error, after the
    /// error hook completes.
    ///
    /// Hooks execute in registration order, interleaved with legacy
    /// [`after_receive`](Self::after_receive) hooks. Registering a setup
    /// handler after a contextual hook drops the contextual hook, because its
    /// state type no longer matches; legacy hooks are kept.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::client::{ClientHookError, WireframeClientBuilder};
    ///
    /// let builder = WireframeClientBuilder::new().try_after_receive(|ctx| {
    ///     if ctx.payload().is_empty() {
    ///         return Err(ClientHookError::new("empty responses are not allowed"));
    ///     }
    ///     Ok(())
    /// });
    /// let _ = builder;
    /// ```
    #[must_use]
    pub fn try_after_receive<H>(mut self, f: H) -> Self
    where
        H: for<'ctx, 'payload> Fn(
                &'ctx mut InboundFrameContext<'payload, C>,
            ) -> Result<(), ClientHookError>
            + Send
            + Sync
            + 'static,
    {
        self.request_hooks
            .after_receive
            .push(InboundHookEntry::Contextual(Arc::new(f)));
        self
    }
}
