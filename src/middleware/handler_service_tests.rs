//! The route service finds the connection's close slot after a rebuild.
//!
//! Middleware may consume a [`ServiceRequest`](super::ServiceRequest) and pass
//! a fresh one to the next service, which drops the slot the connection
//! attached. The connection also publishes the slot for the call, so the route
//! service can still hand its close back while post-handler middleware runs.
//! A rebuild forwarded through a spawned task keeps the close too: the slot is
//! a shared handle the middleware can copy across the task boundary.

use std::sync::Arc;

use super::{CONNECTION_CLOSE, DeferredSlot, HandlerService, Service, ServiceRequest};
use crate::{
    app::{Envelope, Packet, ResponseHandler, Route},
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

/// A rebuild forwarded through a spawned task still publishes the close.
///
/// Tokio task-local values do not follow a `tokio::spawn` child, so the route
/// service inside that child cannot read `CONNECTION_CLOSE`. The slot is a
/// shared handle, so a request that carries it across the boundary still
/// reaches the connection. This is the mechanism a connection scope for
/// middleware would expose; without such a scope the public middleware API
/// cannot copy the handle, and a forwarded reply simply carries its own close.
#[tokio::test(flavor = "current_thread")]
async fn a_spawned_rebuild_publishes_the_handlers_close() {
    let slot = DeferredSlot::new();
    let service =
        HandlerService::<Envelope>::from_owned_route(ROUTE, Route::Response(closing_handler()));

    // The middleware receives the slot on its request, drops the task-local,
    // and forwards a rebuilt request into a spawned task.
    let rebuilt = ServiceRequest::new(Vec::new(), None).with_deferred_slot(slot.clone());
    let child = CONNECTION_CLOSE
        .scope(
            DeferredSlot::new(),
            tokio::spawn(async move { service.call(rebuilt).await }),
        )
        .await
        .expect("the spawned call completes");
    let response = child.expect("the handler service is infallible");

    let (mode, _started) = slot
        .close()
        .expect("the spawned rebuild still publishes the close");
    assert!(
        matches!(mode, CloseMode::Graceful { .. }),
        "the handler asked for a graceful close"
    );
    assert!(
        response.take_deferred().is_some(),
        "the spawned reply remains available for delivery"
    );
}

/// Two route calls each keep their own body and close.
///
/// Middleware may call the wrapped route twice. The second call must not lose
/// its body or its close to the first, and the response returned for the
/// second call must carry the second body. Both calls publish into one
/// connection slot, as they do when a middleware calls `next` twice.
/// The reply one repeated-call fixture request asks for.
///
/// Marker `b'2'` is the second call, which also asks for an immediate close.
fn marked_reply(id: u32, marker: u8) -> Response<Envelope, ErasedProtocolError> {
    let response = Response::Single(Envelope::new(id, None, vec![marker]));
    if marker == b'2' {
        response.close_after(CloseMode::Immediate)
    } else {
        response
    }
}

#[tokio::test]
async fn repeated_calls_keep_their_own_response() {
    let slot = DeferredSlot::new();
    let service = HandlerService::<Envelope>::from_owned_route(
        ROUTE,
        Route::Response(Arc::new(|request: &Envelope| {
            let marker = request.payload_bytes().first().copied().unwrap_or_default();
            let id = request.id();
            Box::pin(async move { marked_reply(id, marker) })
        })),
    );

    let first = CONNECTION_CLOSE
        .scope(
            slot.clone(),
            service.call(ServiceRequest::new(vec![b'1'], None)),
        )
        .await
        .expect("the handler service is infallible");
    let second = CONNECTION_CLOSE
        .scope(
            slot.clone(),
            service.call(ServiceRequest::new(vec![b'2'], None)),
        )
        .await
        .expect("the handler service is infallible");

    let first_body = first.take_deferred().expect("the first body is kept");
    let second_body = second.take_deferred().expect("the second body is kept");
    assert!(
        matches!(second_body, Response::CloseAfter { .. }),
        "the second call's close travels with the second call"
    );
    assert!(
        !matches!(first_body, Response::CloseAfter { .. }),
        "the second call's close must not be applied to the first"
    );
}
