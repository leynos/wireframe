//! Peer-derived bytes must not reach framework logs on a session error.
//!
//! A decoder error can quote the peer input it rejected, and the shared
//! lifecycle logs a failed connection through the `log` facade with `?error`.
//! `NativeSessionError`'s `Debug` is therefore bounded and the driver's
//! termination warning uses bounded fields. These tests drive a decoder
//! that echoes its rejected bytes and assert the sentinel reaches the returned
//! error but no warning.

use std::sync::{Arc, atomic::AtomicUsize};

use wireframe::adapter::NativeApp;
use wireframe_testing::LoggerHandle;

use super::support::{
    CaptureBuffer,
    EchoingLineFraming,
    LineFraming,
    Recorder,
    TestAdapter,
    TestHandler,
    TestResult,
    duplex,
    names_error_class,
    prepare,
    write_raw,
};

/// Peer bytes that the echoing decoder names in its error text.
const PEER_SENTINEL: &str = "peer-payload-sentinel-7F3A";

/// Error result type shared by the helpers below.
type TestError = Box<dyn std::error::Error + Send + Sync>;

/// Capture span creation and warnings on this thread.
fn trace_capture() -> (CaptureBuffer, tracing::subscriber::DefaultGuard) {
    // As in delivery_span_tests, retain two permissive dispatchers so another
    // test registering a warning-only subscriber cannot globally disable the
    // debug span callsites. Only this thread writes to the capture buffer.
    static REGISTRIES: std::sync::OnceLock<[tracing::Dispatch; 2]> = std::sync::OnceLock::new();
    REGISTRIES.get_or_init(|| {
        std::array::from_fn(|_| tracing::Dispatch::new(tracing_subscriber::registry()))
    });
    let capture = CaptureBuffer::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(capture.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::DEBUG)
        .with_span_events(tracing_subscriber::fmt::format::FmtSpan::NEW)
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    tracing::callsite::rebuild_interest_cache();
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
        return Err(format!("missing trace record naming {needle:?}: {lines:?}").into());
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
    let (capture, _tracing) = trace_capture();
    require_peer_error(run_echoing_peer_error().await?)?;
    let lines = capture.lines()?;
    require_bounded_warning(&lines, "native connection terminated with a session error")?;
    let names_class = lines.iter().any(|line| {
        line.contains(" WARN ")
            && line.contains("native connection terminated with a session error")
            && names_error_class(line, "malformed")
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

/// Complete a dispatch before triggering a bounded refusal with one pending
/// slot, so tracing and metrics tests observe the same driver transitions.
pub(super) async fn drive_refusal(command: &str) -> TestResult {
    use std::num::NonZeroUsize;

    use wireframe::adapter::NativeLimits;

    let events = Recorder::default();
    let adapter = TestAdapter::new(events.clone(), Arc::new(AtomicUsize::new(0)));
    let handler = TestHandler::new(events);
    let limits = NativeLimits::new(NonZeroUsize::new(4).ok_or("zero limit")?, NonZeroUsize::MIN)?;
    let app = NativeApp::new(adapter, LineFraming::default(), handler).with_limits(limits);
    let prepared = prepare(app).await?;
    let (mut client, server) = duplex();
    let frames = format!("D{PEER_SENTINEL}\n{command}{PEER_SENTINEL}\n");
    write_raw(&mut client, frames.as_bytes()).await?;
    super::support::expect_error(
        prepared.handle_connection_result(server).await,
        match command {
            "A" => "action pushed after close",
            _ => "pending operations",
        },
    )
}

/// Spans and refusal details remain available without a metrics recorder.
#[rstest::rstest]
#[case::contract("A", "contract_error=\"action_after_close\"")]
#[case::resource("B2", "resource_kind=\"pending_operations\"")]
#[tokio::test]
async fn session_and_dispatch_spans_keep_peer_data_private(
    #[case] command: &str,
    #[case] field: &str,
) -> TestResult {
    let (capture, _tracing) = trace_capture();
    drive_refusal(command).await?;
    let lines = capture.lines()?;
    require_bounded_warning(&lines, field)?;
    require_bounded_warning(&lines, "native.session:native.dispatch")
}
