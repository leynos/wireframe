//! Middleware-aware service that dispatches one registered route.
//!
//! [`HandlerService`] is the prepared form of a route: the handler plus its
//! transformed middleware chain. It lives in its own module so the middleware
//! building blocks in the parent module stay under the module size limit, and
//! so building a service from a route is read next to the services it wraps.

use std::convert::Infallible;

use async_trait::async_trait;
use log::warn;

use super::{Service, ServiceRequest, ServiceResponse};
use crate::{
    app::{Handler, Packet, PacketParts, ResponseHandler, Route},
    hooks::ErasedProtocolError,
};

/// Service that invokes a stored route handler and middleware chain.
pub struct HandlerService<E: Packet> {
    /// Route identifier retained for diagnostics and dispatch metadata.
    id: u32,
    /// Type-erased middleware and handler service.
    svc: Box<dyn Service<Error = Infallible> + Send + Sync>,
    /// Marker to bind the generic parameter `E` without storing a value.
    _marker: std::marker::PhantomData<E>,
}

impl<E: Packet> HandlerService<E> {
    /// Create a new [`HandlerService`] for the given route `id` and `handler`.
    #[must_use]
    pub fn new(id: u32, handler: Handler<E>) -> Self {
        Self {
            id,
            svc: Box::new(RouteService {
                id,
                handler,
                _marker: std::marker::PhantomData,
            }),
            _marker: std::marker::PhantomData,
        }
    }

    /// Construct a `HandlerService` from an existing service implementation.
    #[must_use]
    pub fn from_service(id: u32, svc: impl Service<Error = Infallible> + 'static) -> Self {
        Self {
            id,
            svc: Box::new(svc),
            _marker: std::marker::PhantomData,
        }
    }

    /// Construct a `HandlerService` by consuming a registered route.
    ///
    /// Preparation owns the builder, so the handler `Arc` moves into the
    /// service instead of being cloned. The compatibility path clones the
    /// route first, because it only borrows an unprepared builder. The public
    /// `Handler` and `ResponseHandler` aliases stay `Arc`-shaped because a
    /// caller may legitimately retain a clone of a handler it supplied.
    #[must_use]
    pub(crate) fn from_owned_route(id: u32, route: Route<E>) -> Self {
        match route {
            Route::Unit(handler) => Self::new(id, handler),
            Route::Response(handler) => Self::from_service(
                id,
                ResponseRouteService {
                    id,
                    handler,
                    _marker: std::marker::PhantomData,
                },
            ),
        }
    }

    /// Returns the route identifier associated with this service.
    #[must_use]
    pub const fn id(&self) -> u32 { self.id }
}

/// Concrete service that invokes a packet handler for one route.
struct RouteService<E: Packet> {
    /// Route identifier copied into generated responses.
    id: u32,
    /// Handler invoked after middleware accepts the request.
    handler: Handler<E>,
    /// Keeps the packet type associated with the erased service.
    _marker: std::marker::PhantomData<E>,
}

#[async_trait]
impl<E: Packet> Service for RouteService<E> {
    type Error = Infallible;

    async fn call(&self, req: ServiceRequest<'_>) -> Result<ServiceResponse, Self::Error> {
        // The handler only borrows the envelope, allowing us to consume it
        // afterwards to extract the response payload.
        let connection = req.connection().clone();
        let env = E::from_parts(PacketParts::new(
            self.id,
            req.correlation_id(),
            req.into_inner(),
        ));
        (self.handler.as_ref())(&env, connection).await;
        let parts = env.into_parts();
        let correlation_id = parts.correlation_id();
        let payload = parts.into_payload();
        Ok(ServiceResponse::new(payload, correlation_id))
    }
}

/// Concrete service that invokes a response-building handler for one route.
struct ResponseRouteService<E: Packet> {
    /// Route identifier copied into the request envelope.
    id: u32,
    /// Handler invoked after middleware accepts the request.
    handler: ResponseHandler<E, ErasedProtocolError>,
    /// Keeps the packet type associated with the erased service.
    _marker: std::marker::PhantomData<E>,
}

#[async_trait]
impl<E: Packet> Service for ResponseRouteService<E> {
    type Error = Infallible;

    async fn call(&self, mut req: ServiceRequest<'_>) -> Result<ServiceResponse, Self::Error> {
        // The connection supplies the slot so it can read a close the handler
        // asks for while post-handler middleware is still running. A request
        // rebuilt by middleware must carry that slot explicitly; without one
        // the close cannot reach the connection, and the absence is reported
        // here rather than silently replaced by an unobservable fallback. The
        // connection view travels separately on the request, so a rebuild must
        // copy that too with `ServiceRequest::with_connection`.
        let deferred = req.take_deferred_slot();
        let correlation_id = req.correlation_id();
        let connection = req.connection().clone();
        let env = E::from_parts(PacketParts::new(self.id, correlation_id, req.into_inner()));
        let response = (self.handler.as_ref())(&env, connection).await;
        if deferred.is_none() && response.close_mode().is_some() {
            warn!(concat!(
                "route call carries no connection close slot; the handler's ",
                "close_after is not visible to the connection until the ",
                "response is delivered, and a middleware replacement will ",
                "drop it"
            ));
        }
        let slot = deferred.unwrap_or_default();
        let ticket = slot.publish(response);
        let published = slot.take_published(ticket);
        Ok(ServiceResponse::from_published(correlation_id, published))
    }
}

#[async_trait]
impl<E: Packet> Service for HandlerService<E> {
    type Error = Infallible;

    async fn call(&self, req: ServiceRequest<'_>) -> Result<ServiceResponse, Self::Error> {
        self.svc.call(req).await
    }
}
