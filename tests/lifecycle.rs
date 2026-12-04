//! Tests for connection lifecycle callbacks.
//!
//! They check setup, teardown, and state propagation through helper utilities.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

#[path = "common/fallible_assertions/check.rs"]
mod fallible_check;

#[path = "common/fallible_assertions/check_eq.rs"]
mod fallible_check_eq;

use bytes::BytesMut;
use fallible_check::check;
use fallible_check_eq::check_eq;
use tokio_util::codec::Encoder;
use wireframe::{
    app::{Envelope, Packet},
    serializer::{BincodeSerializer, Serializer},
};
use wireframe_testing::{
    CommonTestEnvelope,
    TEST_MAX_FRAME,
    TestResult,
    decode_frames,
    new_test_codec,
    run_app,
    run_with_duplex_server,
};

type App<E> = wireframe::app::WireframeApp<BincodeSerializer, u32, E>;

type BasicApp = wireframe::app::WireframeApp<BincodeSerializer, (), Envelope>;

fn call_counting_callback<R, A>(
    counter: &Arc<AtomicUsize>,
    result: R,
) -> impl Fn(A) -> Pin<Box<dyn Future<Output = R> + Send>> + Clone + 'static
where
    A: Send + 'static,
    R: Clone + Send + 'static,
{
    let shared_counter = counter.clone();
    move |_| {
        let call_counter = shared_counter.clone();
        let value = result.clone();
        Box::pin(async move {
            call_counter.fetch_add(1, Ordering::SeqCst);
            value
        })
    }
}

fn wireframe_app_with_lifecycle_callbacks<E>(
    setup: &Arc<AtomicUsize>,
    teardown: &Arc<AtomicUsize>,
    state: u32,
) -> wireframe::app::Result<App<E>>
where
    E: Packet,
{
    let setup_cb = call_counting_callback(setup, state);
    let teardown_cb = call_counting_callback(teardown, ());

    let app = App::<E>::new()?
        .on_connection_setup(move |_| setup_cb(()))?
        .on_connection_teardown(teardown_cb)?;

    Ok(app)
}

#[tokio::test]
async fn setup_and_teardown_callbacks_run() -> TestResult<()> {
    let setup_count = Arc::new(AtomicUsize::new(0));
    let teardown_count = Arc::new(AtomicUsize::new(0));

    let app =
        wireframe_app_with_lifecycle_callbacks::<Envelope>(&setup_count, &teardown_count, 42)?;

    run_with_duplex_server(app).await;

    check_eq(
        setup_count.load(Ordering::SeqCst),
        1,
        "setup callback did not run exactly once",
    )?;
    check_eq(
        teardown_count.load(Ordering::SeqCst),
        1,
        "teardown callback did not run exactly once",
    )?;

    Ok(())
}

#[tokio::test]
async fn setup_without_teardown_runs() -> TestResult<()> {
    let counter = Arc::new(AtomicUsize::new(0));
    let cb = call_counting_callback(&counter, ());

    let app = BasicApp::new()?.on_connection_setup(move |_| cb(()))?;

    run_with_duplex_server(app).await;

    check_eq(
        counter.load(Ordering::SeqCst),
        1,
        "setup callback did not run",
    )?;

    Ok(())
}

#[tokio::test]
async fn teardown_without_setup_does_not_run() -> TestResult<()> {
    let counter = Arc::new(AtomicUsize::new(0));
    let cb = call_counting_callback(&counter, ());

    let app = BasicApp::new()?.on_connection_teardown(cb)?;

    run_with_duplex_server(app).await;

    check_eq(
        counter.load(Ordering::SeqCst),
        0,
        "teardown callback should not run",
    )?;

    Ok(())
}

#[tokio::test]
async fn setup_after_teardown_clears_previous_teardown() -> TestResult<()> {
    let setup_count = Arc::new(AtomicUsize::new(0));
    let teardown_count = Arc::new(AtomicUsize::new(0));
    let setup_cb = call_counting_callback(&setup_count, 42_u32);
    let teardown_cb = call_counting_callback(&teardown_count, ());

    let app = BasicApp::new()?
        .on_connection_teardown(teardown_cb)?
        .on_connection_setup(move |_| setup_cb(()))?;

    run_with_duplex_server(app).await;

    check_eq(
        setup_count.load(Ordering::SeqCst),
        1,
        "setup callback did not run",
    )?;
    check_eq(
        teardown_count.load(Ordering::SeqCst),
        0,
        "teardown callback for prior state type should be cleared",
    )?;

    Ok(())
}

/// The drivers preserve the correlation identifier and run lifecycle callbacks.
#[tokio::test]
async fn helpers_preserve_correlation_id_and_run_callbacks() -> TestResult<()> {
    let setup = Arc::new(AtomicUsize::new(0));
    let teardown = Arc::new(AtomicUsize::new(0));

    let app = wireframe_app_with_lifecycle_callbacks::<CommonTestEnvelope>(&setup, &teardown, 7)?
        .route(1, Arc::new(|_: &CommonTestEnvelope, _| Box::pin(async {})))?;

    let env = CommonTestEnvelope {
        id: 1,
        correlation_id: Some(0),
        payload: vec![1],
    };
    let bytes = BincodeSerializer.serialize(&env)?;
    let mut frame = BytesMut::with_capacity(bytes.len() + 4);
    let mut codec = new_test_codec(TEST_MAX_FRAME);
    codec.encode(bytes::Bytes::from(bytes), &mut frame)?;

    let out = run_app(app, vec![frame.to_vec()], None).await?;
    check(!out.is_empty(), "expected response frames")?;

    let frames = decode_frames(&out)?;
    let [first] = frames.as_slice() else {
        return Err(format!("expected a single response frame, got {}", frames.len()).into());
    };
    let (resp, _) = BincodeSerializer.deserialize::<CommonTestEnvelope>(first)?;
    check_eq(resp.correlation_id, Some(0), "correlation id not preserved")?;

    check_eq(
        setup.load(Ordering::SeqCst),
        1,
        "setup callback did not run exactly once",
    )?;
    check_eq(
        teardown.load(Ordering::SeqCst),
        1,
        "teardown callback did not run exactly once",
    )?;

    Ok(())
}
