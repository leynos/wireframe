//! What a route service does with the connection's close slot.
//!
//! Middleware may consume a [`ServiceRequest`](super::ServiceRequest) and pass
//! a fresh one to the next service, dropping the slot the connection attached.
//! A rebuilt request must carry the slot explicitly; without one the handler's
//! close cannot reach the connection, and the absence is logged rather than
//! silently replaced by an unobservable fallback. A public connection scope for
//! middleware is tracked by issue #1014.

use std::sync::Arc;

use wireframe_testing::logger;

use super::{DeferredSlot, HandlerService, Service, ServiceRequest};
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

/// A request rebuilt without the connection's slot reports the lost close.
#[tokio::test]
async fn a_rebuilt_request_without_a_slot_is_reported() {
    let mut log = logger();
    log.clear();
    let service =
        HandlerService::<Envelope>::from_owned_route(ROUTE, Route::Response(closing_handler()));
    // `ServiceRequest::new` models a middleware rebuilding the request.
    let request = ServiceRequest::new(Vec::new(), None);

    let _response = service
        .call(request)
        .await
        .expect("the handler service is infallible");

    let reports: Vec<String> = std::iter::from_fn(|| log.pop())
        .map(|record| record.args().to_owned())
        .filter(|message| message.contains("no connection close slot"))
        .collect();
    assert!(
        !reports.is_empty(),
        "the missing slot must be reported, not silently replaced; captured: {reports:#?}"
    );
}

/// A spawned rebuild that carries the slot still publishes the close.
///
/// Tokio task-local values do not follow a `tokio::spawn` child, so the slot
/// travels on the request itself. `DeferredSlot` is a shared handle, so a
/// middleware that rebuilds in another task can keep the connection's close
/// hand-off by copying it onto the rebuilt request.
#[tokio::test(flavor = "current_thread")]
async fn a_spawned_rebuild_with_the_slot_publishes_the_close() {
    let slot = DeferredSlot::new();
    let service =
        HandlerService::<Envelope>::from_owned_route(ROUTE, Route::Response(closing_handler()));

    let rebuilt = ServiceRequest::new(Vec::new(), None).with_deferred_slot(slot.clone());
    let child = tokio::spawn(async move { service.call(rebuilt).await });
    let _response = child
        .await
        .expect("the spawned call completes")
        .expect("the handler service is infallible");

    let (mode, _started) = slot
        .close()
        .expect("the spawned rebuild still publishes the close");
    assert!(
        matches!(mode, CloseMode::Graceful { .. }),
        "the handler asked for a graceful close"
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

    let first = service
        .call(ServiceRequest::new(vec![b'1'], None).with_deferred_slot(slot.clone()))
        .await
        .expect("the handler service is infallible");
    let second = service
        .call(ServiceRequest::new(vec![b'2'], None).with_deferred_slot(slot.clone()))
        .await
        .expect("the handler service is infallible");

    let first_body = first.take_deferred().expect("the first body is kept");
    let second_body = second.take_deferred().expect("the second body is kept");
    assert!(
        matches!(&first_body, Response::Single(env) if env.payload_bytes() == b"1"),
        "the first call's body is its own"
    );
    assert!(
        matches!(&second_body, Response::CloseAfter { reply, mode }
            if *mode == CloseMode::Immediate
                && matches!(reply.as_ref(), Response::Single(env) if env.payload_bytes() == b"2")),
        "the second call's body and close travel together"
    );
}

/// A rebuild can carry the connection's slot with the supported method.
#[tokio::test]
async fn a_rebuilt_request_that_carries_the_slot_publishes_the_close() {
    let slot = DeferredSlot::new();
    let service =
        HandlerService::<Envelope>::from_owned_route(ROUTE, Route::Response(closing_handler()));
    let original = ServiceRequest::new(Vec::new(), None).with_deferred_slot(slot.clone());
    let mut rebuilt = ServiceRequest::new(Vec::new(), None);
    rebuilt.carry_close_from(&original);

    let _response = service
        .call(rebuilt)
        .await
        .expect("the handler service is infallible");

    let (mode, _started) = slot
        .close()
        .expect("the carried slot publishes the handler's close");
    assert!(
        matches!(mode, CloseMode::Graceful { .. }),
        "the handler asked for a graceful close"
    );
}
