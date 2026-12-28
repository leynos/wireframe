//! One test per `NativeSessionError` class and the clean-close outcome.
//!
//! Drive failures through the prepared application and inspect the returned
//! error to distinguish adapter, contract and transport failures.

use std::sync::{Arc, atomic::AtomicUsize};

use wireframe::adapter::NativeApp;

use super::support::{
    FailingIo,
    LineFraming,
    Recorder,
    TestAdapter,
    TestHandler,
    TestResult,
    duplex,
    expect_error,
    prepare,
    write_line,
};

/// Build a prepared application with a fresh recorder.
macro_rules! prepared {
    () => {{
        let recorder = Recorder::default();
        let adapter = TestAdapter::new(recorder.clone(), Arc::new(AtomicUsize::new(0)));
        let handler = TestHandler::new(recorder);
        prepare(NativeApp::new(adapter, LineFraming::default(), handler)).await?
    }};
}

/// Run one client frame through a prepared application.
async fn run_frame(stream: &mut tokio::io::DuplexStream, frame: &[u8]) -> TestResult {
    write_line(stream, frame).await?;
    Ok(())
}

#[tokio::test]
async fn adapter_classify_error_is_reported() -> TestResult {
    let prepared = prepared!();
    let (mut client, server) = duplex();
    let task = tokio::spawn({
        let connection = Arc::clone(&prepared);
        async move { connection.handle_connection_result(server).await }
    });
    run_frame(&mut client, b"Z").await?;
    let result = task.await.map_err(|_| "connection task failed")?;
    expect_error(result, "adapter failure: classify failed")
}

#[tokio::test]
async fn adapter_complete_error_is_reported() -> TestResult {
    let prepared = prepared!();
    let (mut client, server) = duplex();
    let task = tokio::spawn({
        let connection = Arc::clone(&prepared);
        async move { connection.handle_connection_result(server).await }
    });
    run_frame(&mut client, b"DERR").await?;
    let result = task.await.map_err(|_| "connection task failed")?;
    expect_error(result, "adapter failure: complete failed")
}

#[tokio::test]
async fn contract_violation_is_reported() -> TestResult {
    let prepared = prepared!();
    let (mut client, server) = duplex();
    let task = tokio::spawn({
        let connection = Arc::clone(&prepared);
        async move { connection.handle_connection_result(server).await }
    });
    run_frame(&mut client, b"Apayload").await?;
    let result = task.await.map_err(|_| "connection task failed")?;
    expect_error(
        result,
        "adapter contract violation: action pushed after close",
    )
}

#[tokio::test]
async fn transport_failure_is_reported() -> TestResult {
    let prepared = prepared!();
    let result = prepared.handle_connection_result(FailingIo).await;
    expect_error(result, "transport failure: test transport read failure")
}

#[tokio::test]
async fn clean_end_of_stream_returns_ok() -> TestResult {
    let prepared = prepared!();
    let (client, server) = duplex();
    let task = tokio::spawn({
        let connection = Arc::clone(&prepared);
        async move { connection.handle_connection_result(server).await }
    });
    drop(client);
    let result = task.await.map_err(|_| "connection task failed")?;
    result.map_err(|error| format!("clean end of stream must succeed: {error}").into())
}
