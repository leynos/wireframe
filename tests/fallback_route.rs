//! End-to-end coverage for the unknown-identifier fallback route.
//!
//! A fallback registered with `WireframeApp::fallback` answers a buffered
//! message whose identifier has no registered route. These tests drive a real
//! server over a socket and assert that the fallback sees the original
//! identifier, correlation identifier, and payload; that its reply, including
//! a multi-frame or empty one, reaches the client; that a registered route
//! wins; and that `wrap` middleware does not run for the fallback.

#![cfg(not(loom))]
#![forbid(unsafe_code)]

#[path = "common/fallback_route_support.rs"]
mod support;

#[path = "common/tagging.rs"]
mod tagging;

use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use rstest::rstest;
use tokio::net::TcpListener;
use wireframe::{
    app::{Envelope, Handler, Packet, ResponseHandler, WireframeApp},
    correlation::CorrelatableFrame,
    response::Response,
    test_helpers::ServerTaskGuard,
};
use wireframe_testing::{LoggerHandle, TestResult};

use self::{
    support::{
        CONTROL_ID,
        CORRELATION_ID,
        Recorder,
        SETTLE_WAIT,
        SeenRequest,
        TestApp,
        UNKNOWN_ID,
        assert_fallback_dispatch,
        assert_reply,
        assert_seen,
        assert_silent,
        assert_unknown_warning,
        close_client,
        connect,
        read_envelope,
        reply_within,
        replying_fallback,
        replying_route,
        send_request,
        serve_with,
    },
    tagging::TransformCountingMiddleware,
};

/// Byte the tagging middleware appends to frames it observes.
const TAG: u8 = 0x5a;
/// Identifier the socket fallback answers with no frames.
const EMPTY_ID: u32 = 9_002;

/// A boxed reply future tied to the request it borrowed.
type ReplyFuture<'a> = Pin<Box<dyn Future<Output = Response<Envelope, ()>> + Send + 'a>>;

/// Build a single-frame reply carrying `payload` and the request's identity.
fn single_reply<'a>(request: &'a Envelope, payload: &'static [u8]) -> ReplyFuture<'a> {
    let reply = Envelope::new(request.id(), request.correlation_id(), payload.to_vec());
    Box::pin(async move { Response::Single(reply) })
}

/// A fallback that replies with the payload it received.
fn echo_fallback() -> ResponseHandler<Envelope> {
    Arc::new(|request: &Envelope, _| {
        let payload = request.payload_bytes().to_vec();
        let reply = Envelope::new(request.id(), request.correlation_id(), payload);
        Box::pin(async move { Response::Single(reply) })
    })
}

/// A fallback that answers with no frames.
fn empty_fallback() -> ResponseHandler<Envelope> {
    Arc::new(|_: &Envelope, _| Box::pin(async { Response::Empty }))
}

/// A fallback that replies for one identifier and stays silent for another.
fn socket_fallback() -> ResponseHandler<Envelope> {
    Arc::new(|request: &Envelope, _| {
        let reply = Envelope::new(request.id(), request.correlation_id(), b"unknown".to_vec());
        let silent = request.id() == EMPTY_ID;
        Box::pin(async move {
            if silent {
                Response::Empty
            } else {
                Response::Single(reply)
            }
        })
    })
}

/// A fallback that answers with two frames of its own.
fn multi_frame_fallback() -> ResponseHandler<Envelope> {
    Arc::new(|_request: &Envelope, _| {
        Box::pin(async {
            Response::Vec(vec![
                Envelope::new(11, Some(1), b"one".to_vec()),
                Envelope::new(12, Some(2), b"two".to_vec()),
            ])
        })
    })
}

/// A unit handler that leaves its request unchanged.
fn unit_handler() -> Handler<Envelope> { Arc::new(|_: &Envelope, _| Box::pin(async {})) }

/// A factory for an application whose fallback records requests and replies.
fn recording_factory(
    recorder: Recorder,
) -> impl Fn() -> TestResult<TestApp> + Clone + Send + Sync + 'static {
    move || {
        let seen = recorder.clone();
        let fallback: ResponseHandler<Envelope> = Arc::new(move |request: &Envelope, _| {
            seen.record(request);
            single_reply(request, b"unknown")
        });
        let app: TestApp = WireframeApp::new()?.fallback(fallback);
        Ok(app)
    }
}

/// A factory for an application with a control route and a fallback.
fn control_and_fallback_factory(
    fallback: ResponseHandler<Envelope>,
) -> impl Fn() -> TestResult<TestApp> + Clone + Send + Sync + 'static {
    move || {
        let app: TestApp = WireframeApp::new()?
            .route_response(CONTROL_ID, replying_route(b"known"))?
            .fallback(Arc::clone(&fallback));
        Ok(app)
    }
}

/// A factory for an application with only the control route.
fn control_only_factory() -> impl Fn() -> TestResult<TestApp> + Clone + Send + Sync + 'static {
    || {
        let app: TestApp =
            WireframeApp::new()?.route_response(CONTROL_ID, replying_route(b"known"))?;
        Ok(app)
    }
}

/// A factory for an application whose route and fallback answer differently.
fn precedence_factory() -> impl Fn() -> TestResult<TestApp> + Clone + Send + Sync + 'static {
    || {
        let app: TestApp = WireframeApp::new()?
            .route_response(CONTROL_ID, replying_route(b"route"))?
            .fallback(replying_fallback(b"fallback"));
        Ok(app)
    }
}

/// A factory for an application with one tagged route and an echoing fallback.
fn tagged_factory(
    transforms: Arc<AtomicUsize>,
) -> impl Fn() -> TestResult<TestApp> + Clone + Send + Sync + 'static {
    move || {
        let app: TestApp = WireframeApp::new()?
            .route(CONTROL_ID, unit_handler())?
            .wrap(TransformCountingMiddleware {
                tag: TAG,
                transforms: Arc::clone(&transforms),
            })?
            .fallback(echo_fallback());
        Ok(app)
    }
}

/// The fallback receives the original identity and its reply reaches the peer.
#[tokio::test]
async fn fallback_receives_the_original_identity_and_replies() -> TestResult {
    let mut logger = LoggerHandle::new();
    logger.clear();
    let recorder = Recorder::default();
    let server = serve_with(recording_factory(recorder.clone())).await?;
    logger.clear();
    let reply = server
        .run(async move |running| {
            let mut client = connect(running.address).await?;
            send_request(&mut client, UNKNOWN_ID, CORRELATION_ID, b"ping").await?;
            let reply = read_envelope(&mut client).await?;
            close_client(&mut client).await?;
            Ok(reply)
        })
        .await?;

    assert_reply(&reply, UNKNOWN_ID, CORRELATION_ID, b"unknown");
    assert_seen(
        &recorder.seen()?,
        &[SeenRequest {
            id: UNKNOWN_ID,
            correlation_id: CORRELATION_ID,
            payload: b"ping".to_vec(),
        }],
        "the fallback must see the original identity and payload",
    );
    assert_fallback_dispatch(&mut logger, UNKNOWN_ID, CORRELATION_ID)?;
    Ok(())
}

/// A multi-frame fallback reply writes every frame it returns.
#[tokio::test]
async fn fallback_may_reply_with_several_frames() -> TestResult {
    let server = serve_with(control_and_fallback_factory(multi_frame_fallback())).await?;
    let (first, second) = server
        .run(async move |running| {
            let mut client = connect(running.address).await?;
            send_request(&mut client, UNKNOWN_ID, CORRELATION_ID, b"ping").await?;
            let first = read_envelope(&mut client).await?;
            let second = read_envelope(&mut client).await?;
            close_client(&mut client).await?;
            Ok((first, second))
        })
        .await?;

    // Every reply frame inherits the request's correlation identifier.
    assert_reply(&first, 11, CORRELATION_ID, b"one");
    assert_reply(&second, 12, CORRELATION_ID, b"two");
    Ok(())
}

/// Which application answers an unmatched identifier in the silence cases.
#[derive(Clone, Copy, Debug)]
enum UnmatchedApp {
    /// A registered fallback returns `Response::Empty`.
    EmptyFallback,
    /// No fallback is registered.
    NoFallback,
}

/// An unmatched identifier is silent, and the connection keeps serving.
#[rstest]
#[case::empty_fallback(UnmatchedApp::EmptyFallback)]
#[case::no_fallback(UnmatchedApp::NoFallback)]
#[tokio::test]
async fn an_unmatched_identifier_is_silent_and_the_connection_continues(
    #[case] app: UnmatchedApp,
) -> TestResult {
    let mut logger = LoggerHandle::new();
    logger.clear();
    let server = match app {
        UnmatchedApp::EmptyFallback => {
            serve_with(control_and_fallback_factory(empty_fallback())).await?
        }
        UnmatchedApp::NoFallback => serve_with(control_only_factory()).await?,
    };
    let (has_reply, reply) = server
        .run(async move |running| {
            let mut client = connect(running.address).await?;
            send_request(&mut client, UNKNOWN_ID, CORRELATION_ID, b"ping").await?;
            let has_reply = reply_within(&mut client, SETTLE_WAIT).await?;
            send_request(&mut client, CONTROL_ID, CORRELATION_ID, b"ping").await?;
            let reply = read_envelope(&mut client).await?;
            close_client(&mut client).await?;
            Ok((has_reply, reply))
        })
        .await?;

    assert_silent(has_reply, "an unmatched identifier must not be answered");
    assert_reply(&reply, CONTROL_ID, CORRELATION_ID, b"known");
    if matches!(app, UnmatchedApp::NoFallback) {
        assert_unknown_warning(&mut logger)?;
    } else {
        assert_fallback_dispatch(&mut logger, UNKNOWN_ID, CORRELATION_ID)?;
    }
    Ok(())
}

/// The deprecated entrypoint answers over a real socket, including silence.
#[expect(
    deprecated,
    reason = "covers the deprecated WireframeApp connection entrypoint"
)]
#[tokio::test]
async fn deprecated_entrypoint_answers_unknown_identifiers_over_a_socket() -> TestResult {
    let app: TestApp = WireframeApp::new()?
        .route_response(CONTROL_ID, replying_route(b"known"))?
        .fallback(socket_fallback());
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let server = ServerTaskGuard::new(tokio::spawn(async move {
        let (stream, _) = listener.accept().await?;
        app.handle_connection_result(stream).await
    }));
    let ((has_reply, control), outcome) = server
        .run_and_join(async {
            let mut client = connect(address).await?;
            send_request(&mut client, UNKNOWN_ID, CORRELATION_ID, b"ping").await?;
            let reply = read_envelope(&mut client).await?;
            assert_reply(&reply, UNKNOWN_ID, CORRELATION_ID, b"unknown");

            send_request(&mut client, EMPTY_ID, CORRELATION_ID, b"ping").await?;
            let has_reply = reply_within(&mut client, SETTLE_WAIT).await?;
            send_request(&mut client, CONTROL_ID, CORRELATION_ID, b"ping").await?;
            let control = read_envelope(&mut client).await?;
            close_client(&mut client).await?;
            Ok::<_, wireframe_testing::TestError>((has_reply, control))
        })
        .await
        .map_err(|error| format!("connection task failed: {error}"))?;
    outcome?;

    assert_silent(has_reply, "an empty fallback reply must write nothing");
    assert_reply(&control, CONTROL_ID, CORRELATION_ID, b"known");
    Ok(())
}

/// A registered route takes precedence over the fallback.
#[tokio::test]
async fn registered_route_wins_over_the_fallback() -> TestResult {
    let server = serve_with(precedence_factory()).await?;
    let (registered, unmatched) = server
        .run(async move |running| {
            let mut client = connect(running.address).await?;
            send_request(&mut client, CONTROL_ID, CORRELATION_ID, b"ping").await?;
            let registered = read_envelope(&mut client).await?;
            send_request(&mut client, UNKNOWN_ID, CORRELATION_ID, b"ping").await?;
            let unmatched = read_envelope(&mut client).await?;
            close_client(&mut client).await?;
            Ok((registered, unmatched))
        })
        .await?;

    assert_reply(&registered, CONTROL_ID, CORRELATION_ID, b"route");
    assert_reply(&unmatched, UNKNOWN_ID, CORRELATION_ID, b"fallback");
    Ok(())
}

/// `wrap` middleware does not run for a fallback, but still runs for routes.
#[tokio::test]
async fn fallback_bypasses_wrap_middleware() -> TestResult {
    let transforms = Arc::new(AtomicUsize::new(0));
    let server = serve_with(tagged_factory(Arc::clone(&transforms))).await?;
    let (fallback_reply, control_reply) = server
        .run(async move |running| {
            let mut client = connect(running.address).await?;
            send_request(&mut client, UNKNOWN_ID, CORRELATION_ID, b"x").await?;
            let fallback_reply = read_envelope(&mut client).await?;
            send_request(&mut client, CONTROL_ID, CORRELATION_ID, b"x").await?;
            let control_reply = read_envelope(&mut client).await?;
            close_client(&mut client).await?;
            Ok((fallback_reply, control_reply))
        })
        .await?;

    assert_middleware_exclusion(&fallback_reply, &control_reply, &transforms);
    Ok(())
}

/// Assert the fallback stayed untagged while only the control route was
/// transformed.
fn assert_middleware_exclusion(
    fallback_reply: &Envelope,
    control_reply: &Envelope,
    transforms: &AtomicUsize,
) {
    assert_eq!(
        fallback_reply.payload_bytes(),
        b"x",
        "the fallback must see the untagged request and its reply must stay untagged"
    );
    assert_eq!(
        control_reply.payload_bytes(),
        [b'x', TAG, TAG],
        "the control route must be tagged on the way in and out"
    );
    assert_eq!(
        transforms.load(Ordering::SeqCst),
        1,
        "only the registered route should be transformed during preparation"
    );
}
