//! Fallible, context-aware client request hooks.
//!
//! The legacy [`BeforeSendHook`](super::BeforeSendHook) and
//! [`AfterReceiveHook`](super::AfterReceiveHook) closures receive only a
//! mutable byte buffer. This module adds the contextual forms registered by
//! [`try_before_send`](super::WireframeClientBuilder::try_before_send) and
//! [`try_after_receive`](super::WireframeClientBuilder::try_after_receive).
//! A contextual hook receives a frame [`OutboundFrameContext`] or
//! [`InboundFrameContext`], may inspect the connection state produced by
//! `on_connection_setup`, and may reject the frame with [`ClientHookError`].
//!
//! A rejected frame becomes
//! [`ClientError::HookRejected`](super::ClientError::HookRejected), so callers
//! can match the rejection instead of hoping that a corrupted frame fails
//! deserialization later.
//!
//! Both hook forms share one registration-ordered chain per direction. A
//! contextual hook typed on an earlier connection state is dropped when
//! `on_connection_setup` changes that state type, while every legacy hook is
//! kept in order.

use std::sync::Arc;

use bytes::BytesMut;

use super::{
    frame_origin::{FrameDirection, FrameOrigin},
    hook_error::ClientHookError,
};

/// Context passed to a `try_before_send` hook.
///
/// The context is constructed by the client. Its fields are private and it is
/// non-exhaustive so accessors can be added without another hook signature
/// change. Roadmap item 12.2.1 will add an editor accessor once the approved
/// zero-copy byte container replaces `Vec<u8>`; until then,
/// [`payload_vec_mut`](Self::payload_vec_mut) is the mutation entry point.
///
/// [`state`](Self::state) and [`state_mut`](Self::state_mut) return `None`
/// when the builder has no `on_connection_setup` handler. State is `Some` for
/// every frame once setup has produced it.
///
/// # Examples
///
/// ```
/// use wireframe::client::WireframeClientBuilder;
///
/// struct Session {
///     signed: bool,
/// }
///
/// let builder = WireframeClientBuilder::new()
///     .on_connection_setup(|| async { Session { signed: false } })
///     .try_before_send(|ctx| {
///         if ctx.state().is_some_and(|session| session.signed) {
///             ctx.payload_vec_mut().push(0xff);
///         }
///         Ok(())
///     });
/// let _ = builder;
/// ```
#[non_exhaustive]
pub struct OutboundFrameContext<'a, C> {
    /// Serialized request bytes after serialization and before framing.
    payload: &'a mut Vec<u8>,
    /// Frame kind currently being dispatched.
    origin: FrameOrigin,
    /// Correlation identifier known to the caller, when there is one.
    correlation_id: Option<u64>,
    /// Connection state produced by `on_connection_setup`, when configured.
    state: Option<&'a mut C>,
}

impl<'a, C> OutboundFrameContext<'a, C> {
    /// Construct a context for the dispatch loop.
    pub(crate) const fn new(
        payload: &'a mut Vec<u8>,
        origin: FrameOrigin,
        correlation_id: Option<u64>,
        state: Option<&'a mut C>,
    ) -> Self {
        Self {
            payload,
            origin,
            correlation_id,
            state,
        }
    }

    /// Return the kind of frame being observed.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::client::FrameOrigin;
    ///
    /// fn assert_request(ctx: &wireframe::client::OutboundFrameContext<'_, ()>) {
    ///     assert_eq!(ctx.origin(), FrameOrigin::Request);
    /// }
    /// ```
    #[must_use]
    pub const fn origin(&self) -> FrameOrigin { self.origin }

    /// Return the direction of the frame, which is always outbound.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::client::FrameDirection;
    ///
    /// fn assert_outbound(ctx: &wireframe::client::OutboundFrameContext<'_, ()>) {
    ///     assert_eq!(ctx.direction(), FrameDirection::Outbound);
    /// }
    /// ```
    #[must_use]
    pub const fn direction(&self) -> FrameDirection { FrameDirection::Outbound }

    /// Return the request's correlation identifier when the caller knows it.
    ///
    /// # Examples
    ///
    /// ```
    /// fn assert_correlated(ctx: &wireframe::client::OutboundFrameContext<'_, ()>) {
    ///     let _ = ctx.correlation_id();
    /// }
    /// ```
    #[must_use]
    pub const fn correlation_id(&self) -> Option<u64> { self.correlation_id }

    /// Borrow the connection state produced by `on_connection_setup`.
    ///
    /// Returns `None` when no setup handler was configured.
    ///
    /// # Examples
    ///
    /// ```
    /// fn read_state(ctx: &wireframe::client::OutboundFrameContext<'_, u32>) -> Option<u32> {
    ///     ctx.state().copied()
    /// }
    /// ```
    #[must_use]
    pub fn state(&self) -> Option<&C> { self.state.as_deref() }

    /// Mutably borrow the connection state produced by `on_connection_setup`.
    ///
    /// Returns `None` when no setup handler was configured.
    ///
    /// # Examples
    ///
    /// ```
    /// fn count_frame(ctx: &mut wireframe::client::OutboundFrameContext<'_, u32>) {
    ///     if let Some(count) = ctx.state_mut() {
    ///         *count += 1;
    ///     }
    /// }
    /// ```
    pub fn state_mut(&mut self) -> Option<&mut C> { self.state.as_deref_mut() }

    /// Borrow the serialized payload.
    ///
    /// # Examples
    ///
    /// ```
    /// fn payload_len(ctx: &wireframe::client::OutboundFrameContext<'_, ()>) -> usize {
    ///     ctx.payload().len()
    /// }
    /// ```
    #[must_use]
    pub const fn payload(&self) -> &[u8] { self.payload.as_slice() }

    /// Mutably borrow the serialized payload as a `Vec<u8>`.
    ///
    /// Roadmap item 12.2.1 replaces this with an editor accessor over the
    /// approved byte container.
    ///
    /// # Examples
    ///
    /// ```
    /// fn append_marker(ctx: &mut wireframe::client::OutboundFrameContext<'_, ()>) {
    ///     ctx.payload_vec_mut().push(0xff);
    /// }
    /// ```
    pub const fn payload_vec_mut(&mut self) -> &mut Vec<u8> { self.payload }
}

/// Context passed to a `try_after_receive` hook.
///
/// The context is constructed by the client. Its fields are private and it is
/// non-exhaustive so accessors can be added without another hook signature
/// change. Roadmap item 12.2.1 will add an editor accessor once the approved
/// zero-copy byte container replaces `BytesMut`.
///
/// [`state`](Self::state) and [`state_mut`](Self::state_mut) return `None`
/// when the builder has no `on_connection_setup` handler.
///
/// # Examples
///
/// ```
/// use wireframe::client::WireframeClientBuilder;
///
/// struct Session {
///     expecting_compressed: bool,
/// }
///
/// let builder = WireframeClientBuilder::new()
///     .on_connection_setup(|| async {
///         Session {
///             expecting_compressed: true,
///         }
///     })
///     .try_after_receive(|ctx| {
///         if ctx
///             .state()
///             .is_some_and(|session| session.expecting_compressed)
///         {
///             // Decode, verify, or else reject the frame here.
///         }
///         Ok(())
///     });
/// let _ = builder;
/// ```
#[non_exhaustive]
pub struct InboundFrameContext<'a, C> {
    /// Raw frame bytes read from the transport.
    payload: &'a mut BytesMut,
    /// Frame kind currently being dispatched.
    origin: FrameOrigin,
    /// Correlation identifier the caller expects, when there is one.
    correlation_id: Option<u64>,
    /// Connection state produced by `on_connection_setup`, when configured.
    state: Option<&'a mut C>,
}

impl<'a, C> InboundFrameContext<'a, C> {
    /// Construct a context for the dispatch loop.
    pub(crate) const fn new(
        payload: &'a mut BytesMut,
        origin: FrameOrigin,
        correlation_id: Option<u64>,
        state: Option<&'a mut C>,
    ) -> Self {
        Self {
            payload,
            origin,
            correlation_id,
            state,
        }
    }

    /// Return the kind of frame being observed.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::client::FrameOrigin;
    ///
    /// fn assert_response(ctx: &wireframe::client::InboundFrameContext<'_, ()>) {
    ///     assert_eq!(ctx.origin(), FrameOrigin::Response);
    /// }
    /// ```
    #[must_use]
    pub const fn origin(&self) -> FrameOrigin { self.origin }

    /// Return the direction of the frame, which is always inbound.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::client::FrameDirection;
    ///
    /// fn assert_inbound(ctx: &wireframe::client::InboundFrameContext<'_, ()>) {
    ///     assert_eq!(ctx.direction(), FrameDirection::Inbound);
    /// }
    /// ```
    #[must_use]
    pub const fn direction(&self) -> FrameDirection { FrameDirection::Inbound }

    /// Return the correlation identifier the caller expects.
    ///
    /// Ordinary responses do not carry a correlation identifier at this
    /// point, so `receive` and `call` hooks receive `None`. A
    /// `ResponseStream` knows the request identifier and passes it here.
    ///
    /// # Examples
    ///
    /// ```
    /// fn assert_stream_correlated(ctx: &wireframe::client::InboundFrameContext<'_, ()>) {
    ///     let _ = ctx.correlation_id();
    /// }
    /// ```
    #[must_use]
    pub const fn correlation_id(&self) -> Option<u64> { self.correlation_id }

    /// Borrow the connection state produced by `on_connection_setup`.
    ///
    /// Returns `None` when no setup handler was configured.
    ///
    /// # Examples
    ///
    /// ```
    /// fn read_state(ctx: &wireframe::client::InboundFrameContext<'_, u32>) -> Option<u32> {
    ///     ctx.state().copied()
    /// }
    /// ```
    #[must_use]
    pub fn state(&self) -> Option<&C> { self.state.as_deref() }

    /// Mutably borrow the connection state produced by `on_connection_setup`.
    ///
    /// Returns `None` when no setup handler was configured.
    ///
    /// # Examples
    ///
    /// ```
    /// fn count_frame(ctx: &mut wireframe::client::InboundFrameContext<'_, u32>) {
    ///     if let Some(count) = ctx.state_mut() {
    ///         *count += 1;
    ///     }
    /// }
    /// ```
    pub fn state_mut(&mut self) -> Option<&mut C> { self.state.as_deref_mut() }

    /// Borrow the raw frame payload.
    ///
    /// # Examples
    ///
    /// ```
    /// fn payload_len(ctx: &wireframe::client::InboundFrameContext<'_, ()>) -> usize {
    ///     ctx.payload().len()
    /// }
    /// ```
    #[must_use]
    pub fn payload(&self) -> &[u8] { self.payload.as_ref() }

    /// Mutably borrow the raw frame payload.
    ///
    /// Roadmap item 12.2.1 replaces this with an editor accessor over the
    /// approved byte container.
    ///
    /// # Examples
    ///
    /// ```
    /// fn append_marker(ctx: &mut wireframe::client::InboundFrameContext<'_, ()>) {
    ///     ctx.payload_mut().extend_from_slice(b"marker");
    /// }
    /// ```
    pub const fn payload_mut(&mut self) -> &mut BytesMut { self.payload }
}

/// Contextual hook invoked after serialization and before framing.
///
/// The hook may read connection state, inspect the payload, rewrite it, or
/// return [`ClientHookError`] to reject the frame.
///
/// # Examples
///
/// ```
/// use wireframe::client::TryBeforeSendHook;
///
/// let reject_everything: TryBeforeSendHook<()> =
///     std::sync::Arc::new(|_ctx| Err(wireframe::client::ClientHookError::new("no")));
/// let _ = reject_everything;
/// ```
pub type TryBeforeSendHook<C> = Arc<
    dyn for<'ctx, 'payload> Fn(
            &'ctx mut OutboundFrameContext<'payload, C>,
        ) -> Result<(), ClientHookError>
        + Send
        + Sync,
>;

/// Contextual hook invoked after a frame is read and before deserialization.
///
/// The hook may read connection state, inspect the payload, rewrite it, or
/// return [`ClientHookError`] to reject the frame.
///
/// # Examples
///
/// ```
/// use wireframe::client::TryAfterReceiveHook;
///
/// let accept_everything: TryAfterReceiveHook<()> = std::sync::Arc::new(|_ctx| Ok(()));
/// let _ = accept_everything;
/// ```
pub type TryAfterReceiveHook<C> = Arc<
    dyn for<'ctx, 'payload> Fn(
            &'ctx mut InboundFrameContext<'payload, C>,
        ) -> Result<(), ClientHookError>
        + Send
        + Sync,
>;
