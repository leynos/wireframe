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

/// A handler written inline, naming no error type, still registers.
///
/// `route_response` fixes the handler's protocol error to `()`. Were it
/// generic over the error instead, this call would leave the parameter
/// unconstrained and stop compiling, so the test guards the signature as much
/// as the registration.
#[test]
fn route_response_accepts_an_inline_handler_without_an_error_type() {
    let app: WireframeApp = WireframeApp::new()
        .expect("the default application should build")
        .route_response(
            ROUTE_ID,
            Arc::new(|request: &Envelope| {
                Box::pin(async move { Response::Single(Envelope::new(request.id, None, vec![1])) })
            }),
        )
        .expect("the inline handler should register");

    assert!(app.handlers.contains_key(&ROUTE_ID));
}

/// A handler that names a typed protocol error shares the route table.
#[test]
fn route_fallible_response_registers_beside_route_response() {
    let typed: ResponseHandler<Envelope, std::num::ParseIntError> =
        Arc::new(|_request: &Envelope| Box::pin(async { Response::Empty }));
    let unit: ResponseHandler<Envelope> =
        Arc::new(|_request: &Envelope| Box::pin(async { Response::Empty }));

    let app: WireframeApp = WireframeApp::new()
        .expect("the default application should build")
        .route_fallible_response(ROUTE_ID, typed)
        .expect("the typed handler should register")
        .route_response(ROUTE_ID + 1, unit)
        .expect("the unit handler should register");

    assert_eq!(app.handlers.len(), 2);
}
