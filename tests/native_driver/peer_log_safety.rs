//! Peer-derived bytes must not reach framework logs on a session error.
//!
//! A decoder error can quote the peer input it rejected, and the shared
//! lifecycle logs a failed connection through the `log` facade with `?error`.
//! `NativeSessionError`'s `Debug` is therefore bounded and the driver's
//! termination warning names only `error_class`; these tests drive a decoder
//! that echoes its rejected bytes and assert the sentinel reaches the returned
//! error but no warning.

use std::sync::{Arc, atomic::AtomicUsize};

use wireframe::adapter::NativeApp;
use wireframe_testing::LoggerHandle;

use super::{
    support::{
        CaptureBuffer,
        EchoingLineFraming,
        Recorder,
        TestAdapter,
        TestHandler,
        TestResult,
        duplex,
        prepare,
        write_raw,
    },
    termination_observability::{ErrorClass, names_error_class},
};

/// Peer bytes that the echoing decoder names in its error text.
const PEER_SENTINEL: &str = "peer-payload-sentinel-7F3A";

/// Error result type shared by the helpers below.
type TestError = Box<dyn std::error::Error + Send + Sync>;

/// Build and install a warning-only capture for this thread.
fn warn_capture() -> (CaptureBuffer, tracing::subscriber::DefaultGuard) {
    let capture = CaptureBuffer::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(capture.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    (capture, guard)
}

/// Drive one connection whose echoing decoder rejects a line carrying
/// [`PEER_SENTINEL`], and return the connection's result.
async fn run_echoing_peer_error() -> Result<std::io::Result<()>, TestError> {
    let recorder = Recorder::default();
    let adapter = TestAdapter::new(recorder.clone(), Arc::new(AtomicUsize::new(0)));
    let handler = TestHandler::new(recorder);
    let prepared = prepare(NativeApp::new(
        adapter,
        EchoingLineFraming::default(),
        handler,
    ))
    .await?;
    let (mut client, server) = duplex();
    let task = tokio::spawn(async move { prepared.handle_connection_result(server).await });
    let frame = format!("!{PEER_SENTINEL}\n");
    write_raw(&mut client, frame.as_bytes()).await?;
    task.await.map_err(|_| "connection task failed".into())
}

/// Require a failed connection whose returned error still names the peer
/// bytes, proving the bounded format did not strip them from callers.
fn require_peer_error(result: std::io::Result<()>) -> Result<(), TestError> {
    let error = result
        .err()
        .ok_or("malformed input must end the connection")?;
    if error.to_string().contains(PEER_SENTINEL) {
        Ok(())
    } else {
        Err(format!("returned error should name the peer bytes: {error}").into())
    }
}

/// Require `lines` to contain `needle` and none of [`PEER_SENTINEL`].
fn require_bounded_warning(lines: &[String], needle: &str) -> TestResult {
    if !lines.iter().any(|line| line.contains(needle)) {
        return Err(format!("missing warning naming {needle:?}: {lines:?}").into());
    }
    if lines.iter().any(|line| line.contains(PEER_SENTINEL)) {
        return Err(format!("peer bytes reached a framework warning: {lines:?}").into());
    }
    Ok(())
}

/// A decoder error that names rejected peer bytes does not put those bytes in
/// a tracing framework warning, while the returned error still carries them.
#[tokio::test]
async fn a_decoder_error_naming_peer_bytes_does_not_log_them() -> TestResult {
    let (capture, _tracing) = warn_capture();
    require_peer_error(run_echoing_peer_error().await?)?;
    let lines = capture.lines()?;
    require_bounded_warning(&lines, "native connection terminated with a session error")?;
    let names_class = lines.iter().any(|line| {
        line.contains(" WARN ")
            && line.contains("native connection terminated with a session error")
            && names_error_class(line, ErrorClass::Malformed)
    });
    if names_class {
        Ok(())
    } else {
        Err(format!("missing termination warning: {lines:?}").into())
    }
}

/// Collect the `log` facade records currently buffered for this test.
fn log_lines(logger: &mut LoggerHandle) -> Vec<String> {
    let mut lines = Vec::new();
    while let Some(record) = logger.pop() {
        lines.push(format!("{}: {}", record.level(), record.args()));
    }
    lines
}

/// The shared lifecycle's `log` warning renders the bounded `Debug` of the
/// session error, so peer bytes reach neither that warning nor the tracing
/// one. This uses the global `log` logger because the lifecycle logs through
/// the `log` facade rather than a thread-local tracing subscriber.
#[tokio::test]
async fn lifecycle_log_warning_keeps_peer_bytes_out() -> TestResult {
    let mut logger = LoggerHandle::new();
    logger.clear();
    require_peer_error(run_echoing_peer_error().await?)?;
    let lines = log_lines(&mut logger);
    require_bounded_warning(&lines, "connection terminated with error")?;
    let bounded_debug = lines.iter().any(|line| {
        line.contains("connection terminated with error")
            && line.contains("NativeSessionError { class: \"malformed\"")
    });
    if bounded_debug {
        Ok(())
    } else {
        Err(format!("missing bounded lifecycle warning: {lines:?}").into())
    }
}
