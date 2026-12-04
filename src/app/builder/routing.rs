//! Routing and middleware configuration for `WireframeApp`.
//!
//! [`WireframeApp::route`] and [`WireframeApp::route_response`] register
//! buffered handlers, while [`WireframeApp::streaming_route`] registers a
//! [`StreamingHandler`] that receives a request body as its frames arrive.
//! [`WireframeApp::wrap`] appends a middleware component to the chain that the
//! buffered routes run through.
//!
//! Buffered and streaming registrations share one identifier space, so either
//! insertion rejects an identifier already present in the other map with
//! [`WireframeError::DuplicateRoute`]. Streaming routes stay outside the
//! middleware chain and are served by the dispatch slot in
//! [`crate::app::inbound_handler`].

#[cfg(test)]
#[path = "routing_tests.rs"]
mod tests;

use super::WireframeApp;
use crate::{
    WireframeError,
    app::{
        Packet,
        Route,
        error::Result,
        middleware_types::{
            Handler,
            Middleware,
            ResponseHandler,
            StreamingHandler,
            erase_handler_error,
        },
    },
    codec::FrameCodec,
    serializer::Serializer,
};

impl<S, C, E, F> WireframeApp<S, C, E, F>
where
    S: Serializer + Send + Sync,
    C: Send + 'static,
    E: Packet,
    F: FrameCodec,
{
    /// Register a route that maps `id` to `handler`.
    ///
    /// # Errors
    ///
    /// Returns [`WireframeError::DuplicateRoute`] if a handler for `id`
    /// has already been registered, buffered or streaming.
    pub fn route(self, id: u32, handler: Handler<E>) -> Result<Self> {
        self.insert_route(id, Route::Unit(handler))
    }

    /// Register a route whose handler returns the response to stream.
    ///
    /// This is the streaming counterpart to [`route`](Self::route). The
    /// handler receives the decoded request envelope and returns any
    /// [`Response`](crate::response::Response) variant; `Single`, `Vec`, and
    /// `Empty` complete immediately, while `Stream` and `MultiPacket` are
    /// driven by the connection actor.
    ///
    /// Every emitted frame is stamped with the request's correlation id and
    /// passes through fragmentation, outbound metrics, serialization, codec
    /// wrapping, and the protocol `before_send` hook. A streamed response is
    /// driven to completion before the next inbound frame on the connection is
    /// read. Middleware observes an empty response frame for these routes
    /// because the body travels in a deferred slot; see
    /// [`ServiceResponse`](crate::middleware::ServiceResponse).
    ///
    /// A [`Response::Stream`](crate::response::Response::Stream) may end by
    /// yielding [`WireframeError::Protocol`] with a typed error `PE`. The
    /// stream then stops without a terminator, the installed protocol's
    /// [`handle_error`](crate::hooks::WireframeProtocol::handle_error) hook
    /// receives the value, and the connection serves no further requests.
    /// `PE` must be the protocol's
    /// [`ProtocolError`](crate::hooks::WireframeProtocol::ProtocolError) type:
    /// routes and the protocol are registered independently, so a mismatch is
    /// not a compile error. A mismatched error is logged and skips the hook.
    ///
    /// # Errors
    ///
    /// Returns [`WireframeError::DuplicateRoute`] if a handler for `id` has
    /// already been registered.
    pub fn route_response<PE>(self, id: u32, handler: ResponseHandler<E, PE>) -> Result<Self>
    where
        PE: std::fmt::Debug + Send + Sync + 'static,
    {
        self.insert_route(id, Route::Response(erase_handler_error(handler)))
    }

    /// Insert a route after rejecting duplicate identifiers.
    ///
    /// Buffered and streaming registrations share one identifier space, so a
    /// buffered route may not shadow a streaming route (or the reverse).
    fn insert_route(mut self, id: u32, route: Route<E>) -> Result<Self> {
        if self.handlers.contains_key(&id) || self.streaming_handlers.contains_key(&id) {
            return Err(WireframeError::DuplicateRoute(id));
        }
        self.handlers.insert(id, route);
        Ok(self)
    }

    /// Register a streaming route that maps `id` to `handler`.
    ///
    /// A streaming handler receives [`RequestParts`](crate::request::RequestParts)
    /// and a [`RequestBodyStream`](crate::request::RequestBodyStream) instead
    /// of a fully assembled envelope. When the first frame for `id` completes
    /// the message, the handler still receives a one-chunk stream. Middleware
    /// registered with [`wrap`](Self::wrap) does not run for streaming routes.
    ///
    /// # Errors
    ///
    /// Returns [`WireframeError::DuplicateRoute`] if a handler for `id` has
    /// already been registered, buffered or streaming.
    pub fn streaming_route(mut self, id: u32, handler: StreamingHandler) -> Result<Self> {
        if self.handlers.contains_key(&id) || self.streaming_handlers.contains_key(&id) {
            return Err(WireframeError::DuplicateRoute(id));
        }
        self.streaming_handlers.insert(id, handler);
        Ok(self)
    }

    /// Add a middleware component to the processing pipeline.
    ///
    /// # Errors
    ///
    /// This function currently always succeeds.
    pub fn wrap<M>(mut self, mw: M) -> Result<Self>
    where
        M: Middleware<E> + 'static,
    {
        self.middleware.push(Box::new(mw));
        Ok(self)
    }
}
