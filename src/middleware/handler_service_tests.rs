//! The route service finds the connection's close slot after a rebuild.
//!
//! Middleware may consume a [`ServiceRequest`](super::ServiceRequest) and pass
//! a fresh one to the next service, which drops the slot the connection
//! attached. The connection also publishes the slot for the call, so the route
//! service can still hand its close back while post-handler middleware runs.

use std::sync::Arc;

use super::{CONNECTION_CLOSE, DeferredSlot, HandlerService, Service, ServiceRequest};
use crate::{
    app::{Envelope, ResponseHandler, Route},
    close::CloseMode,
    hooks::ErasedProtocolError,
    response::Response,
};

/// The route identifier used by the fixture.
const ROUTE: u32 = 7;

/// A handler that replies and asks for a graceful close.
fn closing_handler() -> ResponseHandler<Envelope, ErasedProtocolError> {
    Arc::new(|_request: &Envelope| {
        Box::pin(async {
            Response::Single(Envelope::new(ROUTE, None, vec![1]))
                .close_after(CloseMode::graceful(std::time::Duration::from_secs(5)))
        })
    })
}

/// A request rebuilt without the connection's slot still publishes the close.
#[tokio::test]
async fn a_rebuilt_request_publishes_the_handlers_close() {
    let slot = DeferredSlot::new();
    let service =
        HandlerService::<Envelope>::from_owned_route(ROUTE, Route::Response(closing_handler()));
    // `ServiceRequest::new` models a middleware rebuilding the request.
    let request = ServiceRequest::new(Vec::new(), None);

    let response = CONNECTION_CLOSE
        .scope(slot.clone(), service.call(request))
        .await
        .expect("the handler service is infallible");

    let (mode, started) = slot.close().expect("the handler's close is published");
    assert!(
        started <= tokio::time::Instant::now(),
        "the close records the handler's return instant"
    );
    assert!(
        matches!(mode, CloseMode::Graceful { .. }),
        "the handler asked for a graceful close"
    );
    assert!(
        response.take_deferred().is_some(),
        "the reply remains available for delivery"
    );
}
