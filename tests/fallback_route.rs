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
use wireframe::{
    app::{Envelope, Handler, Packet, ResponseHandler, WireframeApp},
    correlation::CorrelatableFrame,
    response::Response,
};
use wireframe_testing::{LoggerHandle, TestResult, logger};

use self::{
    support::{
        CONTROL_ID,
        CORRELATION_ID,
        Recorder,
        SETTLE_WAIT,
        SeenRequest,
        TestApp,
        UNKNOWN_ID,
        assert_reply,
        assert_seen,
        assert_silent,
        assert_unknown_warning,
        close_client,
        connect,
        finish_server,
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

/// A boxed reply future tied to the request it borrowed.
type ReplyFuture<'a> = Pin<Box<dyn Future<Output = Response<Envelope, ()>> + Send + 'a>>;

/// Build a single-frame reply carrying `payload` and the request's identity.
fn single_reply<'a>(request: &'a Envelope, payload: &'static [u8]) -> ReplyFuture<'a> {
    let reply = Envelope::new(request.id(), request.correlation_id(), payload.to_vec());
    Box::pin(async move { Response::Single(reply) })
}

/// A fallback that replies with the payload it received.
fn echo_fallback() -> ResponseHandler<Envelope> {
    Arc::new(|request: &Envelope| {
        let payload = request.payload_bytes().to_vec();
        let reply = Envelope::new(request.id(), request.correlation_id(), payload);
        Box::pin(async move { Response::Single(reply) })
    })
}

/// A fallback that answers with no frames.
fn empty_fallback() -> ResponseHandler<Envelope> {
    Arc::new(|_: &Envelope| Box::pin(async { Response::Empty }))
}

/// A fallback that answers with two frames of its own.
fn multi_frame_fallback() -> ResponseHandler<Envelope> {
    Arc::new(|_request: &Envelope| {
        Box::pin(async {
            Response::Vec(vec![
                Envelope::new(11, Some(1), b"one".to_vec()),
                Envelope::new(12, Some(2), b"two".to_vec()),
            ])
        })
    })
}

/// A unit handler that leaves its request unchanged.
fn unit_handler() -> Handler<Envelope> { Arc::new(|_: &Envelope| Box::pin(async {})) }

/// A factory for an application whose fallback records requests and replies.
fn recording_factory(
    recorder: Recorder,
) -> impl Fn() -> TestResult<TestApp> + Clone + Send + Sync + 'static {
    move || {
        let seen = recorder.clone();
        let fallback: ResponseHandler<Envelope> = Arc::new(move |request: &Envelope| {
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
    let recorder = Recorder::default();
    let server = serve_with(recording_factory(recorder.clone())).await?;
    let mut client = connect(server.address).await?;

    send_request(&mut client, UNKNOWN_ID, CORRELATION_ID, b"ping").await?;
    let reply = read_envelope(&mut client).await?;
    close_client(&mut client).await?;
    finish_server(server).await?;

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
    Ok(())
}

/// A multi-frame fallback reply writes every frame it returns.
#[tokio::test]
async fn fallback_may_reply_with_several_frames() -> TestResult {
    let server = serve_with(control_and_fallback_factory(multi_frame_fallback())).await?;
    let mut client = connect(server.address).await?;

    send_request(&mut client, UNKNOWN_ID, CORRELATION_ID, b"ping").await?;
    let first = read_envelope(&mut client).await?;
    let second = read_envelope(&mut client).await?;
    close_client(&mut client).await?;
    finish_server(server).await?;

    // Every reply frame inherits the request's correlation identifier.
    assert_reply(&first, 11, CORRELATION_ID, b"one");
    assert_reply(&second, 12, CORRELATION_ID, b"two");
    Ok(())
}

/// An empty fallback reply writes nothing and the connection keeps serving.
#[tokio::test]
async fn empty_fallback_reply_is_silent_and_continues() -> TestResult {
    let server = serve_with(control_and_fallback_factory(empty_fallback())).await?;
    let mut client = connect(server.address).await?;

    send_request(&mut client, UNKNOWN_ID, CORRELATION_ID, b"ping").await?;
    let has_reply = reply_within(&mut client, SETTLE_WAIT).await?;
    send_request(&mut client, CONTROL_ID, CORRELATION_ID, b"ping").await?;
    let reply = read_envelope(&mut client).await?;
    close_client(&mut client).await?;
    finish_server(server).await?;

    assert_silent(has_reply, "an empty fallback reply must write nothing");
    assert_reply(&reply, CONTROL_ID, CORRELATION_ID, b"known");
    Ok(())
}

/// A registered route takes precedence over the fallback.
#[tokio::test]
async fn registered_route_wins_over_the_fallback() -> TestResult {
    let server = serve_with(precedence_factory()).await?;
    let mut client = connect(server.address).await?;

    send_request(&mut client, CONTROL_ID, CORRELATION_ID, b"ping").await?;
    let registered = read_envelope(&mut client).await?;
    send_request(&mut client, UNKNOWN_ID, CORRELATION_ID, b"ping").await?;
    let unmatched = read_envelope(&mut client).await?;
    close_client(&mut client).await?;
    finish_server(server).await?;

    assert_reply(&registered, CONTROL_ID, CORRELATION_ID, b"route");
    assert_reply(&unmatched, UNKNOWN_ID, CORRELATION_ID, b"fallback");
    Ok(())
}

/// `wrap` middleware does not run for a fallback, but still runs for routes.
#[tokio::test]
async fn fallback_bypasses_wrap_middleware() -> TestResult {
    let transforms = Arc::new(AtomicUsize::new(0));
    let server = serve_with(tagged_factory(Arc::clone(&transforms))).await?;
    let mut client = connect(server.address).await?;

    send_request(&mut client, UNKNOWN_ID, CORRELATION_ID, b"x").await?;
    let fallback_reply = read_envelope(&mut client).await?;
    send_request(&mut client, CONTROL_ID, CORRELATION_ID, b"x").await?;
    let control_reply = read_envelope(&mut client).await?;
    close_client(&mut client).await?;
    finish_server(server).await?;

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

/// Without a fallback the unknown identifier is logged, dropped, and the
/// connection continues.
#[rstest]
#[tokio::test]
async fn without_a_fallback_the_unknown_identifier_is_logged_and_dropped(
    mut logger: LoggerHandle,
) -> TestResult {
    logger.clear();
    let server = serve_with(control_only_factory()).await?;
    let mut client = connect(server.address).await?;

    send_request(&mut client, UNKNOWN_ID, CORRELATION_ID, b"ping").await?;
    let has_reply = reply_within(&mut client, SETTLE_WAIT).await?;
    send_request(&mut client, CONTROL_ID, CORRELATION_ID, b"ping").await?;
    let reply = read_envelope(&mut client).await?;
    close_client(&mut client).await?;
    finish_server(server).await?;

    assert_silent(has_reply, "a dropped identifier must not be answered");
    assert_reply(&reply, CONTROL_ID, CORRELATION_ID, b"known");
    assert_unknown_warning(&mut logger)?;
    Ok(())
}
