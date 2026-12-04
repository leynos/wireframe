//! Coverage for the identifier space shared by buffered and streaming routes.
//!
//! A buffered route and a streaming route answer the same inbound message
//! identifier, so they cannot be registered independently: whichever is
//! registered first owns the identifier, and the second registration must be
//! rejected rather than silently shadowing it.

use std::sync::Arc;

use rstest::rstest;

use crate::{
    WireframeError,
    app::{Envelope, Handler, ResponseHandler, StreamingHandler, WireframeApp},
    request::{RequestBodyStream, RequestParts},
    response::Response,
};

/// Identifier used by every duplicate-registration case.
const ROUTE_ID: u32 = 7;

/// Which route map a registration targets.
#[derive(Clone, Copy, Debug)]
enum RouteKind {
    /// A buffered route whose handler ignores its request.
    Buffered,
    /// A streaming route whose handler reads nothing and replies nothing.
    Streaming,
}

/// Register `kind` against [`ROUTE_ID`] on `app`.
fn register(app: WireframeApp, kind: RouteKind) -> Result<WireframeApp, WireframeError> {
    match kind {
        RouteKind::Buffered => app.route(ROUTE_ID, buffered_handler()),
        RouteKind::Streaming => app.streaming_route(ROUTE_ID, streaming_handler()),
    }
}

/// A handler that accepts an envelope without changing it.
fn buffered_handler() -> Handler<Envelope> { Arc::new(|_: &Envelope| Box::pin(async {})) }

/// A handler that accepts a body stream and never replies.
fn streaming_handler() -> StreamingHandler {
    Arc::new(|_parts: RequestParts, _body: RequestBodyStream| Box::pin(async { None }))
}

/// Registering one identifier in both kinds of route map is rejected.
#[rstest]
#[case::buffered_then_streaming(RouteKind::Buffered, RouteKind::Streaming)]
#[case::streaming_then_buffered(RouteKind::Streaming, RouteKind::Buffered)]
#[case::streaming_twice(RouteKind::Streaming, RouteKind::Streaming)]
#[case::buffered_twice(RouteKind::Buffered, RouteKind::Buffered)]
fn registering_one_identifier_twice_is_rejected(
    #[case] first: RouteKind,
    #[case] second: RouteKind,
) {
    let app = WireframeApp::new().expect("the default application should build");
    let registered = register(app, first).expect("the first registration should succeed");

    let Err(error) = register(registered, second) else {
        panic!("the second registration must be rejected");
    };

    assert!(
        matches!(error, WireframeError::DuplicateRoute(id) if id == ROUTE_ID),
        "a duplicate identifier must be reported as DuplicateRoute, got {error:?}"
    );
}

/// A response handler that answers with no frames.
fn fallback_handler() -> ResponseHandler<Envelope> {
    Arc::new(|_: &Envelope| Box::pin(async { Response::Empty }))
}

/// Registering a fallback stores it without touching the route tables.
#[test]
fn registering_a_fallback_stores_it() {
    let app: WireframeApp = WireframeApp::new()
        .expect("the default application should build")
        .fallback(fallback_handler());

    assert!(
        app.fallback.is_some(),
        "the registered fallback should be stored on the builder"
    );
    assert!(
        app.handlers.is_empty() && app.streaming_handlers.is_empty(),
        "a fallback must not register a route for any identifier"
    );
}

/// Registering another fallback replaces the earlier one.
#[test]
fn registering_another_fallback_replaces_the_earlier_one() {
    let first = fallback_handler();
    let second = fallback_handler();
    let app: WireframeApp = WireframeApp::new()
        .expect("the default application should build")
        .fallback(Arc::clone(&first))
        .fallback(Arc::clone(&second));

    let stored = app.fallback.as_ref().expect("a fallback should remain");
    assert!(
        Arc::ptr_eq(stored, &second),
        "the most recently registered fallback must win"
    );
}

/// A fallback coexists with a registered route on any identifier.
#[test]
fn a_fallback_coexists_with_registered_routes() {
    let app: WireframeApp = WireframeApp::new()
        .expect("the default application should build")
        .route(ROUTE_ID, buffered_handler())
        .expect("the route should register")
        .fallback(fallback_handler());

    assert!(
        app.handlers.contains_key(&ROUTE_ID),
        "the registered route should stay in the route table"
    );
    assert!(
        app.fallback.is_some(),
        "the fallback should be stored alongside the route"
    );
}

/// A codec change keeps the fallback.
#[test]
fn replacing_the_codec_keeps_the_fallback() {
    let app: WireframeApp = WireframeApp::new()
        .expect("the default application should build")
        .fallback(fallback_handler());

    let replaced = app.with_codec(crate::codec::LengthDelimitedFrameCodec::new(4096));

    assert!(
        replaced.fallback.is_some(),
        "a codec change must not drop the fallback"
    );
}

/// A serializer change keeps the fallback.
#[test]
fn replacing_the_serializer_keeps_the_fallback() {
    let app: WireframeApp = WireframeApp::new()
        .expect("the default application should build")
        .fallback(fallback_handler());

    let replaced = app.serializer(crate::serializer::BincodeSerializer);

    assert!(
        replaced.fallback.is_some(),
        "a serializer change must not drop the fallback"
    );
}

/// Installing a connection setup hook keeps the fallback.
#[test]
fn replacing_the_connection_state_keeps_the_fallback() {
    let app: WireframeApp = WireframeApp::new()
        .expect("the default application should build")
        .fallback(fallback_handler());

    let replaced = app
        .on_connection_setup(|| async {})
        .expect("the setup hook should register");

    assert!(
        replaced.fallback.is_some(),
        "a connection-state change must not drop the fallback"
    );
}

/// Replacing the codec keeps every registered streaming route.
///
/// A `StreamingHandler` takes the request parts and the body stream and
/// returns bytes, so it names no frame type. A codec change therefore has no
/// reason to unregister it, and silently doing so would drop a route the
/// caller registered before the call.
#[test]
fn replacing_the_codec_keeps_streaming_routes() {
    let app: WireframeApp = WireframeApp::new()
        .expect("the default application should build")
        .streaming_route(ROUTE_ID, streaming_handler())
        .expect("the streaming route should register");

    let replaced = app.with_codec(crate::codec::LengthDelimitedFrameCodec::new(4096));

    assert!(
        replaced.streaming_handlers.contains_key(&ROUTE_ID),
        "a codec change must not unregister a streaming route"
    );
}
