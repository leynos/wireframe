//! Response container shared by handlers and middleware.
//!
//! [`ServiceResponse`] carries the frame bytes middleware may inspect, and,
//! for a route registered with
//! [`WireframeApp::route_response`](crate::app::WireframeApp::route_response), a
//! deferred [`Response`] body that owns a stream or channel. Keeping the
//! deferred machinery here leaves the middleware chain in the parent module.

use std::sync::{Arc, Mutex, PoisonError};

use tokio::{sync::Notify, time::Instant};

use super::FrameContainer;
use crate::{app::Envelope, close::CloseMode, hooks::ErasedProtocolError, response::Response};

/// Shared take-once slot holding a route's explicit response body.
///
/// Clones of a [`ServiceResponse`] share the slot, so whichever copy is
/// consumed first takes the body exactly once.
pub(super) type DeferredBody = Arc<Mutex<Option<Response<Envelope, ErasedProtocolError>>>>;

/// Hand-off of a route handler's response from inside the middleware chain.
///
/// The connection cannot see a [`ServiceResponse`] until the chain returns,
/// but a handler's graceful close deadline starts when the handler returns.
/// The route service publishes its response here as soon as it is built, so
/// the connection records the close while any remaining middleware is still
/// running and the deadline can bound that middleware.
#[derive(Clone)]
pub(crate) struct DeferredSlot {
    /// Response the route handler built, shared with its `ServiceResponse`.
    body: DeferredBody,
    /// When the handler stored its response.
    started: Arc<Mutex<Option<Instant>>>,
    /// Wakes the connection when `body` is first filled.
    filled: Arc<Notify>,
}

impl Default for DeferredSlot {
    fn default() -> Self { Self::new() }
}

impl std::fmt::Debug for DeferredSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeferredSlot")
            .field("filled", &self.is_filled())
            .finish()
    }
}

impl DeferredSlot {
    /// Create an empty slot.
    pub(crate) fn new() -> Self {
        Self {
            body: Arc::new(Mutex::new(None)),
            started: Arc::new(Mutex::new(None)),
            filled: Arc::new(Notify::new()),
        }
    }

    /// Publish the handler's response and the instant it became available.
    ///
    /// Only the first call has an effect: the slot holds one response.
    pub(crate) fn fill(&self, response: Response<Envelope, ErasedProtocolError>) {
        {
            let mut body = self.body.lock().unwrap_or_else(PoisonError::into_inner);
            if body.is_some() {
                return;
            }
            *body = Some(response);
        }
        *self.started.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
        self.filled.notify_one();
    }

    /// The body a [`ServiceResponse`] carries for later delivery.
    pub(crate) fn into_body(self) -> DeferredBody { Arc::clone(&self.body) }

    /// Whether the handler has published its response yet.
    fn is_filled(&self) -> bool {
        self.body
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }

    /// Wait until the handler publishes its response.
    pub(crate) async fn filled(&self) { self.filled.notified().await; }

    /// When the handler built its response, if it has published one.
    ///
    /// The instant survives the body being taken for delivery, so the reply
    /// window can still be measured from the handler's return.
    pub(crate) fn started(&self) -> Option<Instant> {
        *self.started.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The close the published response asks for, with its start instant.
    pub(crate) fn close(&self) -> Option<(CloseMode, Instant)> {
        let body = self.body.lock().unwrap_or_else(PoisonError::into_inner);
        let mode = body.as_ref().and_then(Response::close_mode)?;
        let started = self.started.lock().unwrap_or_else(PoisonError::into_inner);
        Some((mode, (*started)?))
    }
}

/// Response produced by a handler or middleware.
///
/// A route registered with
/// [`WireframeApp::route_response`](crate::app::WireframeApp::route_response)
/// stores its [`Response`] body out of band. [`frame`](Self::frame) then stays
/// empty, and mutating it does not change what the connection actor writes.
/// Cloning shares that take-once body slot, so the first consumer takes the
/// body and later clones see none; equality and `Debug` ignore the body's
/// contents. Middleware that constructs a fresh `ServiceResponse` discards the
/// deferred body, but a close that body asked for still applies: a graceful
/// close keeps the deadline the handler stated and bounds the replacement, and
/// an immediate close is applied after the replacement is written.
#[derive(Default)]
pub struct ServiceResponse {
    /// Payload returned by a handler and later encoded for transport.
    inner: FrameContainer<Vec<u8>>,
    /// Correlation metadata carried by the response.
    correlation_id: Option<u64>,
    /// Optional response body produced by a streaming route handler.
    ///
    /// The body is stored out of band because it may own a channel or stream
    /// that cannot be represented as frame bytes. Middleware that mutates
    /// [`frame_mut`](Self::frame_mut) therefore does not alter a deferred body,
    /// and middleware that constructs a fresh `ServiceResponse` discards it.
    deferred: Option<DeferredBody>,
}

impl Clone for ServiceResponse {
    /// Clone the response, sharing any deferred body with the original.
    fn clone(&self) -> Self {
        Self {
            inner: FrameContainer::new(self.inner.frame().clone()),
            correlation_id: self.correlation_id,
            deferred: self.deferred.clone(),
        }
    }
}

impl PartialEq for ServiceResponse {
    /// Compare the visible frame bytes and correlation metadata.
    ///
    /// Deferred bodies are excluded because they may own live channels and are
    /// consumed exactly once.
    fn eq(&self, other: &Self) -> bool {
        self.inner.frame() == other.inner.frame() && self.correlation_id == other.correlation_id
    }
}

impl std::fmt::Debug for ServiceResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServiceResponse")
            .field("frame", &self.inner.frame())
            .field("correlation_id", &self.correlation_id)
            .field("has_deferred_body", &self.deferred.is_some())
            .finish()
    }
}

impl ServiceResponse {
    /// Create a new [`ServiceResponse`] containing the given frame bytes.
    #[must_use]
    pub const fn new(frame: Vec<u8>, correlation_id: Option<u64>) -> Self {
        Self {
            inner: FrameContainer::new(frame),
            correlation_id,
            deferred: None,
        }
    }

    /// Create a response carrying a route handler's explicit response body.
    ///
    /// The frame bytes remain available to middleware, but the deferred body
    /// is what the connection streams; byte mutations do not apply to it.
    #[must_use]
    pub(crate) const fn with_deferred(
        frame: Vec<u8>,
        correlation_id: Option<u64>,
        deferred: DeferredBody,
    ) -> Self {
        Self {
            inner: FrameContainer::new(frame),
            correlation_id,
            deferred: Some(deferred),
        }
    }

    /// Take the deferred response body, if one is still present.
    ///
    /// The slot is shared between clones and can be taken once; later calls
    /// return `None`.
    pub(crate) fn take_deferred(&self) -> Option<Response<Envelope, ErasedProtocolError>> {
        let slot = self.deferred.as_ref()?;
        slot.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    /// The close the deferred response asks for, if any.
    ///
    /// Borrows the body rather than taking it. A handler's close deadline runs
    /// from the moment it returns, which can be while a push write is still in
    /// flight, so the connection needs to read the mode before the body is
    /// consumed for delivery.
    pub(crate) fn deferred_close_mode(&self) -> Option<CloseMode> {
        let slot = self.deferred.as_ref()?;
        slot.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .and_then(Response::close_mode)
    }

    /// Borrow the inner frame bytes.
    #[must_use]
    pub const fn frame(&self) -> &[u8] { self.inner.frame().as_slice() }

    /// Mutable access to the response frame bytes.
    #[must_use]
    pub const fn frame_mut(&mut self) -> &mut Vec<u8> { self.inner.frame_mut() }

    /// Return the correlation identifier associated with this response, if any.
    #[must_use]
    pub const fn correlation_id(&self) -> Option<u64> { self.correlation_id }

    /// Set or clear the correlation identifier.
    #[must_use]
    pub const fn set_correlation_id(&mut self, correlation_id: Option<u64>) -> &mut Self {
        self.correlation_id = correlation_id;
        self
    }

    /// Consume the response, yielding the raw frame bytes.
    #[must_use]
    pub fn into_inner(self) -> Vec<u8> { self.inner.into_inner() }
}
