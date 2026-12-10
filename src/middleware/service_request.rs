//! The request value a middleware chain passes to its services.
//!
//! [`ServiceRequest`] carries one buffered request through the chain: the
//! frame bytes, the correlation identifier, and the [`ConnectionView`] of the
//! connection it arrived on. It also carries the slot a response-building
//! route publishes its reply through, which the connection supplies. It lives
//! in its own module so the service traits in the parent module stay under the
//! module size limit.

use super::{DeferredSlot, FrameContainer};
use crate::app::ConnectionView;

/// Incoming request wrapper passed through middleware.
///
/// The lifetime is that of the [`ConnectionView`] the request carries: a
/// request dispatched by a connection borrows that connection's state, and a
/// request built with [`ServiceRequest::new`] is `'static` because it belongs
/// to none.
#[derive(Debug)]
pub struct ServiceRequest<'conn> {
    /// Mutable payload presented to the middleware chain.
    inner: FrameContainer<Vec<u8>>,
    /// Correlation metadata preserved across middleware transformations.
    correlation_id: Option<u64>,
    /// View of the connection the request arrived on.
    connection: ConnectionView<'conn>,
    /// Slot a response-building route publishes its reply through.
    ///
    /// The connection creates it so a handler's close deadline can start when
    /// the handler returns, even while post-handler middleware still runs.
    deferred: Option<DeferredSlot>,
}

impl ServiceRequest<'static> {
    /// Create a new [`ServiceRequest`] from raw frame bytes.
    ///
    /// The request carries a [detached](ConnectionView::detached) view; use
    /// [`with_connection`](Self::with_connection) to attach one.
    #[must_use]
    pub const fn new(frame: Vec<u8>, correlation_id: Option<u64>) -> Self {
        Self {
            inner: FrameContainer::new(frame),
            correlation_id,
            connection: ConnectionView::detached(),
            deferred: None,
        }
    }
}

impl<'conn> ServiceRequest<'conn> {
    /// Attach the view of the connection this request arrived on.
    ///
    /// The connection runtime calls this before dispatch. Tests call it to
    /// exercise middleware that reads connection identity or state.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use wireframe::{app::ConnectionView, middleware::ServiceRequest, session::ConnectionId};
    ///
    /// let view = ConnectionView::detached().with_connection_id(ConnectionId::new(9));
    /// let request = ServiceRequest::new(vec![1], None).with_connection(view);
    /// assert_eq!(
    ///     request.connection().connection_id(),
    ///     Some(ConnectionId::new(9))
    /// );
    /// ```
    #[must_use]
    pub fn with_connection(self, connection: ConnectionView<'_>) -> ServiceRequest<'_> {
        ServiceRequest {
            inner: self.inner,
            correlation_id: self.correlation_id,
            connection,
            // Attaching a view must not lose the slot the connection supplied.
            deferred: self.deferred,
        }
    }

    /// Return the view of the connection this request arrived on.
    ///
    /// Clone the view to keep it after forwarding the request to the next
    /// service; the clone outlives the request.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use wireframe::middleware::ServiceRequest;
    ///
    /// let request = ServiceRequest::new(Vec::new(), None);
    /// assert_eq!(request.connection().connection_id(), None);
    /// ```
    #[must_use]
    pub const fn connection(&self) -> &ConnectionView<'conn> { &self.connection }
    /// Attach the slot a response-building route publishes its reply through.
    #[must_use]
    pub(crate) fn with_deferred_slot(mut self, slot: DeferredSlot) -> Self {
        self.deferred = Some(slot);
        self
    }

    /// Take the publish slot, leaving the request without one.
    pub(crate) const fn take_deferred_slot(&mut self) -> Option<DeferredSlot> {
        self.deferred.take()
    }

    /// Carry the connection's close slot from the request this one replaces.
    ///
    /// Middleware that rebuilds a [`ServiceRequest`] should call this so the
    /// handler's close and its graceful deadline still reach the connection.
    /// Without it, the rebuilt request carries no slot and the route service
    /// reports the absence.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use wireframe::middleware::ServiceRequest;
    ///
    /// let original = ServiceRequest::new(vec![1], Some(7));
    /// let mut rebuilt = ServiceRequest::new(vec![2], Some(7));
    /// rebuilt.carry_close_from(&original);
    /// ```
    pub fn carry_close_from(&mut self, original: &Self) {
        self.deferred.clone_from(&original.deferred);
    }

    /// Borrow the underlying frame bytes.
    #[must_use]
    pub const fn frame(&self) -> &[u8] { self.inner.frame().as_slice() }

    /// Return the correlation identifier associated with this request, if any.
    #[must_use]
    pub const fn correlation_id(&self) -> Option<u64> { self.correlation_id }

    /// Set or clear the correlation identifier on the request.
    #[must_use]
    pub const fn set_correlation_id(&mut self, correlation_id: Option<u64>) -> &mut Self {
        self.correlation_id = correlation_id;
        self
    }

    /// Mutable access to the inner frame bytes.
    #[must_use]
    pub const fn frame_mut(&mut self) -> &mut Vec<u8> { self.inner.frame_mut() }

    /// Consume the request, returning the inner frame bytes.
    #[must_use]
    pub fn into_inner(self) -> Vec<u8> { self.inner.into_inner() }
}
