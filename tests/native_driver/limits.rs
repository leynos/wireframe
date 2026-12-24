//! Byte caps, action limits and pending limits enforced by the driver.

use std::{
    num::NonZeroUsize,
    sync::{Arc, atomic::AtomicUsize},
};

use tokio::io::AsyncWriteExt;
use wireframe::adapter::{NativeApp, NativeLimits};

use super::support::{
    LineFraming,
    Recorder,
    TestAdapter,
    TestHandler,
    TestResult,
    duplex,
    expect_error,
    prepare,
    write_line,
    write_raw,
};

#[tokio::test]
async fn inbound_cap_exhaustion_is_reported() -> TestResult {
    let recorder = Recorder::default();
    let adapter = TestAdapter::new(recorder.clone(), Arc::new(AtomicUsize::new(0)));
    let handler = TestHandler::new(recorder);
    let prepared = prepare(NativeApp::new(adapter, LineFraming::new(8, 64), handler)).await?;
    let (mut client, server) = duplex();
    let task = tokio::spawn({
        let connection = Arc::clone(&prepared);
        async move { connection.handle_connection_result(server).await }
    });
    write_raw(&mut client, b"0123456789").await?;
    let result = task.await.map_err(|_| "connection task failed")?;
    expect_error(result, "inbound frame bytes")
}

#[tokio::test]
async fn outbound_cap_exhaustion_is_reported() -> TestResult {
    let recorder = Recorder::default();
    let adapter = TestAdapter::new(recorder.clone(), Arc::new(AtomicUsize::new(0)));
    let handler = TestHandler::new(recorder);
    let prepared = prepare(NativeApp::new(adapter, LineFraming::new(64, 4), handler)).await?;
    let (mut client, server) = duplex();
    let task = tokio::spawn({
        let connection = Arc::clone(&prepared);
        async move { connection.handle_connection_result(server).await }
    });
    write_line(&mut client, b"Dabc").await?;
    let result = task.await.map_err(|_| "connection task failed")?;
    expect_error(result, "outbound frame bytes")
}

#[tokio::test]
async fn action_limit_exhaustion_is_reported() -> TestResult {
    let recorder = Recorder::default();
    let adapter = TestAdapter::new(recorder.clone(), Arc::new(AtomicUsize::new(0)));
    let handler = TestHandler::new(recorder);
    let limits = NativeLimits::new(
        NonZeroUsize::new(1).unwrap_or(NonZeroUsize::MIN),
        NonZeroUsize::new(4).unwrap_or(NonZeroUsize::MIN),
    )?;
    let app = NativeApp::new(adapter, LineFraming::default(), handler).with_limits(limits);
    let prepared = prepare(app).await?;
    let (mut client, server) = duplex();
    let task = tokio::spawn({
        let connection = Arc::clone(&prepared);
        async move { connection.handle_connection_result(server).await }
    });
    write_line(&mut client, b"Mpayload").await?;
    let result = task.await.map_err(|_| "connection task failed")?;
    expect_error(result, "per-frame actions")
}

#[tokio::test]
async fn pending_limit_exhaustion_is_reported() -> TestResult {
    let recorder = Recorder::default();
    let adapter = TestAdapter::new(recorder.clone(), Arc::new(AtomicUsize::new(0)));
    let handler = TestHandler::new(recorder);
    let limits = NativeLimits::new(
        NonZeroUsize::new(4).unwrap_or(NonZeroUsize::MIN),
        NonZeroUsize::new(1).unwrap_or(NonZeroUsize::MIN),
    )?;
    let app = NativeApp::new(adapter, LineFraming::default(), handler).with_limits(limits);
    let prepared = prepare(app).await?;
    let (mut client, server) = duplex();
    let task = tokio::spawn({
        let connection = Arc::clone(&prepared);
        async move { connection.handle_connection_result(server).await }
    });
    write_line(&mut client, b"B2payload").await?;
    let result = task.await.map_err(|_| "connection task failed")?;
    expect_error(result, "pending operations")
}

#[tokio::test]
async fn malformed_input_and_truncated_frames_are_reported() -> TestResult {
    let recorder = Recorder::default();
    let adapter = TestAdapter::new(recorder.clone(), Arc::new(AtomicUsize::new(0)));
    let handler = TestHandler::new(recorder);
    let prepared = prepare(NativeApp::new(adapter, LineFraming::default(), handler)).await?;
    let (mut first_client, first_server) = duplex();
    let first_task = tokio::spawn({
        let connection = Arc::clone(&prepared);
        async move { connection.handle_connection_result(first_server).await }
    });
    write_raw(&mut first_client, b"!\n").await?;
    let first_result = first_task.await.map_err(|_| "connection task failed")?;
    expect_error(first_result, "malformed input: malformed line frame")?;

    let (mut second_client, second_server) = duplex();
    let second_task = tokio::spawn({
        let connection = Arc::clone(&prepared);
        async move { connection.handle_connection_result(second_server).await }
    });
    write_raw(&mut second_client, b"partial").await?;
    second_client.shutdown().await?;
    let second_result = second_task.await.map_err(|_| "connection task failed")?;
    expect_error(
        second_result,
        "malformed input: truncated frame at end of stream",
    )
}
