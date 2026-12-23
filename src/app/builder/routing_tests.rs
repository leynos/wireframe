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
    app::{Envelope, Handler, Packet, ResponseHandler, StreamingHandler, WireframeApp},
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
fn buffered_handler() -> Handler<Envelope> { Arc::new(|_: &Envelope, _| Box::pin(async {})) }

/// A handler that accepts a body stream and never replies.
fn streaming_handler() -> StreamingHandler {
    Arc::new(|_parts: RequestParts, _body: RequestBodyStream, _| Box::pin(async { None }))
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
    Arc::new(|_: &Envelope, _| Box::pin(async { Response::Empty }))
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

/// Builder rebuilds keep the fallback across every type-changing transition.
#[test]
fn builder_rebuilds_keep_the_fallback() {
    let app: WireframeApp = WireframeApp::new()
        .expect("the default application should build")
        .fallback(fallback_handler());

    let codec_app = app.with_codec(crate::test_helpers::frame_codec::TestCodec::default());
    assert!(
        codec_app.fallback.is_some(),
        "a codec change must not drop the fallback"
    );

    let serializer_app = codec_app.serializer(RebuildSerializer);
    assert!(
        serializer_app.fallback.is_some(),
        "a serializer change must not drop the fallback"
    );

    let hooked_app = serializer_app
        .on_connection_setup(|_| async { 0_u8 })
        .expect("the setup hook should register");
    assert!(
        hooked_app.fallback.is_some(),
        "a connection-state change must not drop the fallback"
    );
}

/// A distinct serializer type proving rebuilds preserve the fallback across a
/// type change. Its encoding methods are never exercised by these tests.
#[derive(Clone, Copy, Debug, Default)]
struct RebuildSerializer;

impl crate::serializer::Serializer for RebuildSerializer {
    fn serialize<M>(&self, _value: &M) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>>
    where
        M: crate::message::EncodeWith<Self>,
    {
        Err("the rebuild serializer is not used for encoding".into())
    }

    fn deserialize<M>(
        &self,
        _bytes: &[u8],
    ) -> Result<(M, usize), Box<dyn std::error::Error + Send + Sync>>
    where
        M: crate::message::DecodeWith<Self>,
    {
        Err("the rebuild serializer is not used for decoding".into())
    }
}

/// Apply a codec change while keeping the builder's other parameters generic.
fn with_test_codec<S, C, E, F>(
    app: WireframeApp<S, C, E, F>,
) -> WireframeApp<S, C, E, crate::test_helpers::frame_codec::TestCodec>
where
    S: crate::serializer::Serializer + Send + Sync,
    C: Send + 'static,
    E: Packet,
    F: crate::codec::FrameCodec,
{
    app.with_codec(crate::test_helpers::frame_codec::TestCodec::default())
}

/// Apply a serializer change while keeping the builder's other parameters
/// generic.
fn with_test_serializer<S, C, E, F>(
    app: WireframeApp<S, C, E, F>,
) -> WireframeApp<RebuildSerializer, C, E, F>
where
    S: crate::serializer::Serializer + Send + Sync,
    C: Send + 'static,
    E: Packet,
    F: crate::codec::FrameCodec + Default,
{
    app.serializer(RebuildSerializer)
}

/// Apply a connection-state change while keeping the builder's other
/// parameters generic.
fn with_test_setup<S, C, E, F>(app: WireframeApp<S, C, E, F>) -> WireframeApp<S, u8, E, F>
where
    S: crate::serializer::Serializer + Send + Sync,
    C: Send + 'static,
    E: Packet,
    F: crate::codec::FrameCodec,
{
    app.on_connection_setup(|_| async { 0_u8 })
        .expect("the setup hook should register")
}

/// Apply each named rebuild in order, asserting the fallback survives.
macro_rules! assert_transitions {
    ($app:expr, $($step:ident),+ $(,)?) => {{
        let app = $app;
        $(
            let app = $step(app);
            assert!(
                app.fallback.is_some(),
                "a builder rebuild must not drop the fallback"
            );
        )+
        drop(app);
    }};
}

proptest::proptest! {
    /// Every ordering of the three type-changing rebuilds keeps the fallback.
    #[test]
    fn every_builder_transition_order_keeps_the_fallback(order in 0_u8..6) {
        let app: WireframeApp = WireframeApp::new()
            .expect("the default application should build")
            .fallback(fallback_handler());
        match order {
            0 => assert_transitions!(app, with_test_codec, with_test_serializer, with_test_setup),
            1 => assert_transitions!(app, with_test_codec, with_test_setup, with_test_serializer),
            2 => assert_transitions!(app, with_test_serializer, with_test_codec, with_test_setup),
            3 => assert_transitions!(app, with_test_serializer, with_test_setup, with_test_codec),
            4 => assert_transitions!(app, with_test_setup, with_test_codec, with_test_serializer),
            _ => assert_transitions!(app, with_test_setup, with_test_serializer, with_test_codec),
        }
    }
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
            Arc::new(|request: &Envelope, _| {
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
        Arc::new(|_request: &Envelope, _| Box::pin(async { Response::Empty }));
    let unit: ResponseHandler<Envelope> =
        Arc::new(|_request: &Envelope, _| Box::pin(async { Response::Empty }));

    let app: WireframeApp = WireframeApp::new()
        .expect("the default application should build")
        .route_fallible_response(ROUTE_ID, typed)
        .expect("the typed handler should register")
        .route_response(ROUTE_ID + 1, unit)
        .expect("the unit handler should register");

    assert_eq!(app.handlers.len(), 2);
}
