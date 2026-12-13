//! Response container shared by handlers and middleware.
//!
//! [`ServiceResponse`] carries the frame bytes middleware may inspect, and,
//! for a route registered with
//! [`WireframeApp::route_response`](crate::app::WireframeApp::route_response), a
//! deferred [`Response`] body that owns a stream or channel. Keeping the
//! deferred machinery here leaves the middleware chain in the parent module.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::{sync::Notify, time::Instant};

use super::FrameContainer;
use crate::{app::Envelope, close::CloseMode, hooks::ErasedProtocolError, response::Response};

/// One route handler's response, handed over as the handler builds it.
///
/// The close and the body travel together because middleware may replace the
/// body while the handler's close still applies.
pub(super) struct PublishedClose {
    /// Response the route handler built, until it is taken by its response.
    body: Option<Response<Envelope, ErasedProtocolError>>,
    /// The close the handler asked for, copied out of the body.
    ///
    /// The body may be replaced or dropped before the connection reads it, so
    /// the close and the instant are recorded when the handler publishes.
    close: Option<CloseMode>,
    /// When the handler stored its response.
    started: Instant,
}

/// Shared log of the responses a request's route invocations published.
///
/// Middleware may invoke the wrapped route more than once. Each invocation
/// appends its own entry and its [`ServiceResponse`] takes that entry, so a
/// later call cannot lose its body or its close to an earlier one. The log is
/// created per request, so entries do not accumulate across a connection's
/// lifetime.
pub(super) type DeferredBodies = Arc<Mutex<Vec<PublishedClose>>>;

/// Shared take-once slot holding the body one [`ServiceResponse`] carries.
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
///
/// The handle is a cheap clone of one shared log. The connection creates it,
/// every request carries it, and a middleware that rebuilds a request or
/// forwards one into a spawned task can copy it, so the route service always
/// publishes into the same hand-off the connection watches.
#[derive(Clone, Default)]
pub(crate) struct DeferredSlot {
    /// Responses published by this request's route invocations, in order.
    bodies: DeferredBodies,
    /// Wakes the connection when a response is first published.
    filled: Arc<Notify>,
}

/// Where a published entry sits in the request's log.
///
/// A route invocation takes its entry by index rather than by recency, so a
/// middleware's second call cannot consume the first call's body.
#[derive(Clone, Copy)]
pub(crate) struct SlotTicket(usize);

/// The body, close, and build instant one published entry hands over.
///
/// Grouped because the three travel together; a stale ticket yields an empty
/// entry with no body, close, or instant.
pub(crate) struct PublishedEntry {
    /// The response body, moved out of the log.
    pub(crate) body: Option<Response<Envelope, ErasedProtocolError>>,
    /// The close the published response asked for.
    pub(crate) close: Option<CloseMode>,
    /// When the handler built the response.
    pub(crate) started: Option<Instant>,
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
            bodies: Arc::new(Mutex::new(Vec::new())),
            filled: Arc::new(Notify::new()),
        }
    }

    /// Publish one invocation's response and return where it was stored.
    ///
    /// Each call appends its own entry, so a middleware that calls the route
    /// twice keeps both responses.
    pub(crate) fn publish(&self, response: Response<Envelope, ErasedProtocolError>) -> SlotTicket {
        self.publish_at(response, Instant::now())
    }

    /// Publish one invocation's response with an explicit build instant.
    ///
    /// A caller that already holds the instant the handler returned passes it
    /// here, so the close deadline starts from that instant rather than from
    /// whenever the publication ran.
    pub(crate) fn publish_at(
        &self,
        response: Response<Envelope, ErasedProtocolError>,
        now: Instant,
    ) -> SlotTicket {
        let published = PublishedClose {
            close: response.close_mode(),
            started: now,
            body: Some(response),
        };
        let ticket = {
            let mut bodies = self.lock();
            bodies.push(published);
            SlotTicket(bodies.len() - 1)
        };
        // `notify_one` stores a permit when the connection is not yet parked on
        // the watch, so a publish that lands between select passes is still
        // observed rather than lost.
        self.filled.notify_one();
        ticket
    }

    /// Take the entry published under `ticket`.
    ///
    /// The body is moved out of the log, while the entry keeps its close and
    /// instant so a replacement response can still apply the handler's close.
    /// A stale ticket yields an empty entry.
    pub(crate) fn take_published(&self, ticket: SlotTicket) -> PublishedEntry {
        let mut bodies = self.lock();
        match bodies.get_mut(ticket.0) {
            Some(entry) => PublishedEntry {
                body: entry.body.take(),
                close: entry.close,
                started: Some(entry.started),
            },
            None => PublishedEntry {
                body: None,
                close: None,
                started: None,
            },
        }
    }

    /// Whether any handler has published its response yet.
    fn is_filled(&self) -> bool { !self.lock().is_empty() }

    /// Wait until the handler publishes its response.
    pub(crate) async fn filled(&self) { self.filled.notified().await; }

    /// When the newest published response was built, if any.
    ///
    /// The instant survives the body being taken for delivery, so the reply
    /// window can still be measured from the handler's return.
    pub(crate) fn started(&self) -> Option<Instant> {
        self.lock().last().map(|published| published.started)
    }

    /// The close a published response asks for, with its start instant.
    ///
    /// A graceful deadline is preferred over an immediate close because only a
    /// graceful close needs recording before the reply is delivered: an
    /// immediate close is applied after delivery, while a later graceful call
    /// must still bound middleware that is already running. Within one mode the
    /// earliest publication wins, so a second call cannot change what the first
    /// reply promised.
    pub(crate) fn close(&self) -> Option<(CloseMode, Instant)> {
        let bodies = self.lock();
        let graceful = bodies
            .iter()
            .find(|published| matches!(published.close, Some(CloseMode::Graceful { .. })));
        let chosen =
            graceful.or_else(|| bodies.iter().find(|published| published.close.is_some()))?;
        Some((chosen.close?, chosen.started))
    }

    /// Lock the published entries, ignoring a poisoned lock.
    fn lock(&self) -> MutexGuard<'_, Vec<PublishedClose>> {
        self.bodies.lock().unwrap_or_else(PoisonError::into_inner)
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
    /// The close the published entry asked for, kept after the body is taken.
    deferred_close: Option<CloseMode>,
    /// When the route handler built the published entry, if this response
    /// carries one.
    deferred_started: Option<Instant>,
}

impl Clone for ServiceResponse {
    /// Clone the response, sharing any deferred body with the original.
    fn clone(&self) -> Self {
        Self {
            inner: FrameContainer::new(self.inner.frame().clone()),
            correlation_id: self.correlation_id,
            deferred: self.deferred.clone(),
            deferred_close: self.deferred_close,
            deferred_started: self.deferred_started,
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
            .field("deferred_close", &self.deferred_close)
            .field("deferred_started", &self.deferred_started)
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
            deferred_close: None,
            deferred_started: None,
        }
    }

    /// Create a response carrying a route handler's explicit response body.
    ///
    /// The frame bytes remain available to middleware, but the deferred body
    /// is what the connection streams; byte mutations do not apply to it. The
    /// route service builds its replies with [`from_published`](Self::from_published);
    /// this constructor exists for test services that hand over a prebuilt
    /// body.
    #[cfg(test)]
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
            deferred_close: None,
            deferred_started: None,
        }
    }

    /// Create a response from an entry already taken from its slot.
    ///
    /// The constructor only packs the owned value; the slot write happened in
    /// [`DeferredSlot::take_published`], so building a response has no shared
    /// side effect.
    #[must_use]
    pub(crate) fn from_published(correlation_id: Option<u64>, entry: PublishedEntry) -> Self {
        Self {
            inner: FrameContainer::new(Vec::new()),
            correlation_id,
            deferred: Some(Arc::new(Mutex::new(entry.body))),
            deferred_close: entry.close,
            deferred_started: entry.started,
        }
    }

    /// Take the deferred response body, if one is still present.
    ///
    /// The slot is shared between clones and can be taken once; later calls
    /// return `None`.
    pub(crate) fn take_deferred(&self) -> Option<Response<Envelope, ErasedProtocolError>> {
        let deferred = self.deferred.as_ref()?;
        deferred
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    /// The close the deferred response asks for, if any.
    ///
    /// Borrows the body rather than taking it. A handler's close deadline runs
    /// from the moment it returns, which can be while a push write is still in
    /// flight, so the connection needs to read the mode before the body is
    /// consumed for delivery.
    pub(crate) const fn deferred_close_mode(&self) -> Option<CloseMode> { self.deferred_close }

    /// When the handler built this response, if it came from a route.
    pub(crate) const fn deferred_started(&self) -> Option<Instant> { self.deferred_started }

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
