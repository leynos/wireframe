//! Client connection lifecycle and request hooks.
//!
//! This module defines callback types for client-side connection lifecycle
//! events and per-request middleware hooks. Lifecycle hooks fire at connection
//! boundaries (setup, teardown, error). Request hooks fire on every outgoing
//! frame and every incoming frame, enabling symmetric instrumentation with
//! the server's middleware stack.

use std::{future::Future, pin::Pin, sync::Arc};

use bytes::BytesMut;

use super::{
    ClientError,
    frame_hooks::{
        ContextSeed,
        InboundFrameContext,
        OutboundFrameContext,
        TryAfterReceiveHook,
        TryBeforeSendHook,
    },
    frame_origin::FrameOrigin,
    hook_error::ClientHookError,
};

/// A boxed future that is `Send` with a specified lifetime.
///
/// This type alias reduces verbosity in handler type signatures.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Handler invoked when a client connection is established.
///
/// Called after the transport is established (a fresh TCP connection or a
/// caller-supplied stream) and preamble exchange, if configured, succeeds. The
/// handler can perform authentication or other setup tasks and returns
/// connection-specific state stored for the connection's lifetime.
///
/// # Examples
///
/// ```rust,no_run
/// use std::sync::Arc;
///
/// use wireframe::client::ClientConnectionSetupHandler;
///
/// struct SessionState {
///     session_id: u64,
/// }
///
/// let setup: ClientConnectionSetupHandler<SessionState> =
///     Arc::new(|| Box::pin(async { SessionState { session_id: 42 } }));
/// ```
pub type ClientConnectionSetupHandler<C> = Arc<dyn Fn() -> BoxFuture<'static, C> + Send + Sync>;

/// Handler invoked when a client connection is closed.
///
/// Called when the connection is explicitly closed via
/// [`WireframeClient::close`](super::WireframeClient::close). The handler
/// receives the connection state produced by the setup handler.
///
/// # Examples
///
/// ```rust,no_run
/// use std::sync::Arc;
///
/// use wireframe::client::ClientConnectionTeardownHandler;
///
/// struct SessionState {
///     session_id: u64,
/// }
///
/// let teardown: ClientConnectionTeardownHandler<SessionState> = Arc::new(|state| {
///     Box::pin(async move {
///         println!("Session {} closed", state.session_id);
///     })
/// });
/// ```
pub type ClientConnectionTeardownHandler<C> =
    Arc<dyn Fn(C) -> BoxFuture<'static, ()> + Send + Sync>;

/// Handler invoked when the client encounters an error.
///
/// Called when an error occurs during send, receive, or call operations. The
/// handler receives a reference to the error for logging or recovery actions.
/// The handler is invoked before the error is returned to the caller.
///
/// # Examples
///
/// ```rust,no_run
/// use std::sync::Arc;
///
/// use wireframe::client::ClientErrorHandler;
///
/// let error_handler: ClientErrorHandler = Arc::new(|err| {
///     Box::pin(async move {
///         eprintln!("Client error: {err}");
///     })
/// });
/// ```
pub type ClientErrorHandler =
    Arc<dyn for<'a> Fn(&'a ClientError) -> BoxFuture<'a, ()> + Send + Sync>;

/// Configuration for client lifecycle hooks.
///
/// This struct holds the optional lifecycle callbacks configured via the
/// builder. It is used internally to pass hook configuration from the builder
/// to the client runtime.
pub(crate) struct LifecycleHooks<C> {
    /// Callback invoked when the connection is established.
    pub(crate) connect: Option<ClientConnectionSetupHandler<C>>,
    /// Callback invoked when the connection is closed.
    pub(crate) disconnect: Option<ClientConnectionTeardownHandler<C>>,
    /// Callback invoked when an error occurs.
    pub(crate) error: Option<ClientErrorHandler>,
}

impl<C> Clone for LifecycleHooks<C> {
    fn clone(&self) -> Self {
        Self {
            connect: self.connect.clone(),
            disconnect: self.disconnect.clone(),
            error: self.error.clone(),
        }
    }
}

impl<C> Default for LifecycleHooks<C> {
    fn default() -> Self {
        Self {
            connect: None,
            disconnect: None,
            error: None,
        }
    }
}

/// Hook invoked after serialization, before a frame is written to the
/// transport.
///
/// The hook receives a mutable reference to the serialized bytes, allowing
/// inspection or modification (e.g., prepending an authentication token,
/// logging frame size, incrementing a metrics counter).
///
/// # Examples
///
/// ```rust
/// use std::sync::{
///     Arc,
///     atomic::{AtomicUsize, Ordering},
/// };
///
/// use wireframe::client::BeforeSendHook;
///
/// let counter = Arc::new(AtomicUsize::new(0));
/// let count = counter.clone();
/// let hook: BeforeSendHook = Arc::new(move |_bytes: &mut Vec<u8>| {
///     count.fetch_add(1, Ordering::Relaxed);
/// });
/// ```
pub type BeforeSendHook = Arc<dyn Fn(&mut Vec<u8>) + Send + Sync>;

/// Runs every before-send hook in registration order.
///
/// This is the dispatch loop the client executes after serialization, factored
/// out so benchmark harnesses time the same code the client runs instead of a
/// reimplementation that could drift from it.
pub(crate) fn dispatch_before_send(hooks: &[BeforeSendHook], bytes: &mut Vec<u8>) {
    for hook in hooks {
        hook(bytes);
    }
}

/// Benchmark entry point for the before-send dispatch loop.
///
/// Exists only with the `test-support` feature so a harness outside the crate
/// can measure the same dispatch path the client uses.
///
/// # Examples
///
/// ```ignore
/// let hooks: Vec<BeforeSendHook> = vec![Arc::new(|_bytes: &mut Vec<u8>| ())];
/// let mut buffer = vec![0_u8; 32];
/// wireframe::client::benchmark_run_before_send_hooks(&hooks, &mut buffer);
/// ```
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn benchmark_run_before_send_hooks(hooks: &[BeforeSendHook], bytes: &mut Vec<u8>) {
    dispatch_before_send(hooks, bytes);
}

/// Hook invoked after a frame is read from the transport, before
/// deserialization.
///
/// The hook receives a mutable reference to the raw bytes, allowing
/// inspection or modification before the deserializer processes them.
///
/// # Examples
///
/// ```rust
/// use std::sync::{
///     Arc,
///     atomic::{AtomicUsize, Ordering},
/// };
///
/// use wireframe::client::AfterReceiveHook;
///
/// let counter = Arc::new(AtomicUsize::new(0));
/// let count = counter.clone();
/// let hook: AfterReceiveHook = Arc::new(move |_bytes: &mut bytes::BytesMut| {
///     count.fetch_add(1, Ordering::Relaxed);
/// });
/// ```
pub type AfterReceiveHook = Arc<dyn Fn(&mut BytesMut) + Send + Sync>;

/// One entry in the outbound hook chain.
///
/// Legacy and contextual hooks share one chain so registration order is
/// preserved across both forms.
pub(crate) enum OutboundHookEntry<C> {
    /// A synchronous `Fn(&mut Vec<u8>)` closure.
    Legacy(BeforeSendHook),
    /// A fallible, context-aware closure.
    Contextual(TryBeforeSendHook<C>),
}

/// One entry in the inbound hook chain.
pub(crate) enum InboundHookEntry<C> {
    /// A synchronous `Fn(&mut BytesMut)` closure.
    Legacy(AfterReceiveHook),
    /// A fallible, context-aware closure.
    Contextual(TryAfterReceiveHook<C>),
}

/// Configuration for client request/response hooks.
///
/// Stores hooks that fire on every outgoing frame (after serialization) and
/// every incoming frame (before deserialization). Multiple hooks of each type
/// may be registered; they execute in registration order, mixing legacy and
/// contextual forms in the order they were added.
pub(crate) struct RequestHooks<C> {
    /// Hooks invoked before each outgoing frame is sent.
    pub(crate) before_send: Vec<OutboundHookEntry<C>>,
    /// Hooks invoked after each incoming frame is received.
    pub(crate) after_receive: Vec<InboundHookEntry<C>>,
}

impl<C> Clone for RequestHooks<C> {
    fn clone(&self) -> Self {
        Self {
            before_send: self.before_send.clone(),
            after_receive: self.after_receive.clone(),
        }
    }
}

impl<C> Clone for OutboundHookEntry<C> {
    fn clone(&self) -> Self {
        match self {
            Self::Legacy(hook) => Self::Legacy(hook.clone()),
            Self::Contextual(hook) => Self::Contextual(hook.clone()),
        }
    }
}

impl<C> Clone for InboundHookEntry<C> {
    fn clone(&self) -> Self {
        match self {
            Self::Legacy(hook) => Self::Legacy(hook.clone()),
            Self::Contextual(hook) => Self::Contextual(hook.clone()),
        }
    }
}

impl<C> Default for RequestHooks<C> {
    fn default() -> Self {
        Self {
            before_send: Vec::new(),
            after_receive: Vec::new(),
        }
    }
}

impl<C> RequestHooks<C> {
    /// Retarget the chain at a new connection state type.
    ///
    /// A contextual hook closes over the state type it was registered for, so
    /// it cannot follow a setup handler that changes `C`. Legacy hooks do not
    /// depend on `C` and are retained in their original order.
    pub(crate) fn retype<C2>(self) -> RequestHooks<C2> {
        let before_send = self
            .before_send
            .into_iter()
            .filter_map(|entry| match entry {
                OutboundHookEntry::Legacy(hook) => Some(OutboundHookEntry::Legacy(hook)),
                OutboundHookEntry::Contextual(_) => None,
            })
            .collect();
        let after_receive = self
            .after_receive
            .into_iter()
            .filter_map(|entry| match entry {
                InboundHookEntry::Legacy(hook) => Some(InboundHookEntry::Legacy(hook)),
                InboundHookEntry::Contextual(_) => None,
            })
            .collect();
        RequestHooks {
            before_send,
            after_receive,
        }
    }
}

/// Labels shared by every hook in one dispatch.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FrameInfo {
    /// The kind of frame being dispatched.
    pub(crate) origin: FrameOrigin,
    /// The correlation identifier the caller knows, when there is one.
    pub(crate) correlation_id: Option<u64>,
}

impl FrameInfo {
    /// Build the labels for one frame dispatch.
    pub(crate) const fn new(origin: FrameOrigin, correlation_id: Option<u64>) -> Self {
        Self {
            origin,
            correlation_id,
        }
    }
}

/// Run the outbound hook chain in registration order.
///
/// Stops at the first contextual hook that returns an error. Legacy hooks are
/// infallible and always run until a contextual rejection intervenes.
pub(crate) fn dispatch_outbound_hooks<C>(
    entries: &[OutboundHookEntry<C>],
    payload: &mut Vec<u8>,
    frame: FrameInfo,
    mut state: Option<&mut C>,
) -> Result<(), ClientHookError> {
    for entry in entries {
        match entry {
            // Route through the canonical loop so the benchmark harness keeps
            // timing the same legacy dispatch the client executes.
            OutboundHookEntry::Legacy(hook) => {
                dispatch_before_send(std::slice::from_ref(hook), payload);
            }
            OutboundHookEntry::Contextual(hook) => {
                let mut context = OutboundFrameContext {
                    payload: &mut *payload,
                    seed: ContextSeed::new(
                        frame.origin,
                        frame.correlation_id,
                        state.as_deref_mut(),
                    ),
                };
                hook(&mut context)?;
            }
        }
    }
    Ok(())
}

/// Run the inbound hook chain in registration order.
///
/// Stops at the first contextual hook that returns an error. Legacy hooks are
/// infallible and always run until a contextual rejection intervenes.
pub(crate) fn dispatch_inbound_hooks<C>(
    entries: &[InboundHookEntry<C>],
    payload: &mut BytesMut,
    frame: FrameInfo,
    mut state: Option<&mut C>,
) -> Result<(), ClientHookError> {
    for entry in entries {
        match entry {
            InboundHookEntry::Legacy(hook) => hook(payload),
            InboundHookEntry::Contextual(hook) => {
                let mut context = InboundFrameContext {
                    payload: &mut *payload,
                    seed: ContextSeed::new(
                        frame.origin,
                        frame.correlation_id,
                        state.as_deref_mut(),
                    ),
                };
                hook(&mut context)?;
            }
        }
    }
    Ok(())
}
