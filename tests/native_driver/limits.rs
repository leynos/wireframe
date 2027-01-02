//! Byte caps, action limits and pending limits enforced by the driver.
//!
//! Feed the prepared application frames that exhaust each budget and check
//! which resource the resulting session error identifies.

use std::{
    num::NonZeroUsize,
    sync::{Arc, atomic::AtomicUsize},
};

use tokio::io::AsyncWriteExt;
use wireframe::adapter::{
    Decoded,
    FrameLimits,
    NativeApp,
    NativeDecoder,
    NativeFraming,
    NativeLimits,
};

use super::support::{
    LineEncoder,
    LineFraming,
    Recorder,
    TestAdapter,
    TestFrame,
    TestHandler,
    TestResult,
    duplex,
    expect_error,
    prepare,
    write_line,
    write_raw,
};

/// One limit scenario: framing caps, optional action and pending limits, and
/// the peer input that must report `needle`.
struct LimitCase {
    /// Framing caps.
    framing: LineFraming,
    /// Optional action and pending limits.
    limits: Option<NativeLimits>,
    /// Peer bytes written before waiting for the connection result.
    input: &'static [u8],
    /// Whether `input` gets a trailing newline.
    line: bool,
    /// Substring expected in the reported error.
    needle: &'static str,
}

impl LimitCase {
    /// A case with default framing and limits.
    fn new(framing: LineFraming, input: &'static [u8], needle: &'static str) -> Self {
        Self {
            framing,
            limits: None,
            input,
            line: true,
            needle,
        }
    }

    /// Attach action and pending limits.
    fn with_limits(mut self, limits: NativeLimits) -> Self {
        self.limits = Some(limits);
        self
    }

    /// Send `input` without a trailing newline.
    const fn raw(mut self) -> Self {
        self.line = false;
        self
    }
}

/// Run one limit case and assert the connection reports the expected error.
async fn assert_limit_case(case: LimitCase) -> TestResult {
    let recorder = Recorder::default();
    let adapter = TestAdapter::new(recorder.clone(), Arc::new(AtomicUsize::new(0)));
    let handler = TestHandler::new(recorder);
    let mut app = NativeApp::new(adapter, case.framing, handler);
    if let Some(limits) = case.limits {
        app = app.with_limits(limits);
    }
    let prepared = prepare(app).await?;
    let (mut client, server) = duplex();
    let task = tokio::spawn({
        let connection = Arc::clone(&prepared);
        async move { connection.handle_connection_result(server).await }
    });
    if case.line {
        write_line(&mut client, case.input).await?;
    } else {
        write_raw(&mut client, case.input).await?;
    }
    let result = task.await.map_err(|_| "connection task failed")?;
    expect_error(result, case.needle)
}

/// A non-zero limit configuration helper.
fn limits(
    actions: usize,
    pending: usize,
) -> Result<NativeLimits, Box<dyn std::error::Error + Send + Sync>> {
    Ok(NativeLimits::new(
        NonZeroUsize::new(actions).ok_or("actions must be non-zero")?,
        NonZeroUsize::new(pending).ok_or("pending must be non-zero")?,
    )?)
}

#[tokio::test]
async fn inbound_cap_exhaustion_is_reported() -> TestResult {
    let case = LimitCase::new(
        LineFraming::new(8, 64),
        b"0123456789",
        "inbound frame bytes",
    )
    .raw();
    assert_limit_case(case).await
}

#[tokio::test]
async fn outbound_cap_exhaustion_is_reported() -> TestResult {
    let case = LimitCase::new(LineFraming::new(64, 4), b"Dabc", "outbound frame bytes");
    assert_limit_case(case).await
}

#[tokio::test]
async fn action_limit_exhaustion_is_reported() -> TestResult {
    let case = LimitCase::new(LineFraming::default(), b"Mpayload", "per-frame actions")
        .with_limits(limits(1, 4)?);
    assert_limit_case(case).await
}

#[tokio::test]
async fn pending_limit_exhaustion_is_reported() -> TestResult {
    let case = LimitCase::new(LineFraming::default(), b"B2payload", "pending operations")
        .with_limits(limits(4, 1)?);
    assert_limit_case(case).await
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

/// A decoder that retains every byte in its own state and yields a line frame
/// only when a newline arrives. The driver buffer is always left empty.
#[derive(Clone, Debug, Default)]
struct HoardingDecoder {
    /// Bytes consumed into this decoder for the frame in progress.
    held: Vec<u8>,
}

impl NativeDecoder for HoardingDecoder {
    type Frame = TestFrame;
    type Error = std::convert::Infallible;

    fn decode(&mut self, src: &mut bytes::BytesMut) -> Result<Decoded<TestFrame>, Self::Error> {
        self.held.extend_from_slice(src);
        src.clear();
        let Some(pos) = self.held.iter().position(|byte| *byte == b'\n') else {
            return Ok(Decoded::NeedMoreBytes);
        };
        let line: Vec<u8> = self.held.drain(..=pos).collect();
        // Bytes past the yielded frame belong to the next frame and stay in
        // the driver buffer, as the `NativeDecoder` contract requires.
        let rest = std::mem::take(&mut self.held);
        src.extend_from_slice(&rest);
        Ok(Decoded::Frame(TestFrame {
            bytes: line.get(..pos).unwrap_or_default().to_vec(),
        }))
    }
}

/// Framing whose incremental decoder hoards bytes instead of leaving them in
/// the driver buffer.
#[derive(Clone, Copy, Debug)]
struct HoardingFraming {
    /// Byte caps the driver enforces.
    limits: FrameLimits,
}

impl HoardingFraming {
    /// Build framing with explicit inbound and outbound caps.
    fn new(inbound: usize, outbound: usize) -> Self {
        let inbound_cap =
            std::num::NonZeroUsize::new(inbound).unwrap_or(std::num::NonZeroUsize::MIN);
        let outbound_cap =
            std::num::NonZeroUsize::new(outbound).unwrap_or(std::num::NonZeroUsize::MIN);
        Self {
            limits: FrameLimits::new(inbound_cap, outbound_cap),
        }
    }
}

impl NativeFraming for HoardingFraming {
    type Inbound = TestFrame;
    type Outbound = TestFrame;
    type Decoder = HoardingDecoder;
    type Encoder = LineEncoder;

    fn decoder(&self) -> HoardingDecoder { HoardingDecoder::default() }

    fn encoder(&self) -> LineEncoder { LineEncoder }

    fn limits(&self) -> FrameLimits { self.limits }
}

/// An incremental decoder that consumes bytes and returns `NeedMoreBytes` must
/// still hit the inbound byte cap.
#[tokio::test]
async fn incremental_decoder_cannot_exceed_inbound_cap() -> TestResult {
    let recorder = Recorder::default();
    let adapter = TestAdapter::new(recorder.clone(), Arc::new(AtomicUsize::new(0)));
    let handler = TestHandler::new(recorder);
    let app = NativeApp::new(adapter, HoardingFraming::new(8, 64), handler);
    let result = run_hoarding_case(app, b"0123456789", false).await?;
    expect_error(result, "inbound frame bytes")
}

/// Ending the stream while an incremental decoder holds a partial frame is a
/// truncated frame, not a clean close.
#[tokio::test]
async fn incremental_decoder_eof_reports_truncated_frame() -> TestResult {
    let recorder = Recorder::default();
    let adapter = TestAdapter::new(recorder.clone(), Arc::new(AtomicUsize::new(0)));
    let handler = TestHandler::new(recorder);
    let app = NativeApp::new(adapter, HoardingFraming::new(64, 64), handler);
    let result = run_hoarding_case(app, b"partial", true).await?;
    expect_error(result, "malformed input: truncated frame at end of stream")
}

/// Drive one hoarding-decoder connection and return its result.
async fn run_hoarding_case<H>(
    app: NativeApp<TestAdapter, HoardingFraming, H>,
    input: &[u8],
    close_after: bool,
) -> Result<std::io::Result<()>, Box<dyn std::error::Error + Send + Sync>>
where
    H: wireframe::adapter::NativeHandler<TestAdapter>,
{
    let prepared = prepare(app).await?;
    let (mut client, server) = duplex();
    let task = tokio::spawn({
        let connection = Arc::clone(&prepared);
        async move { connection.handle_connection_result(server).await }
    });
    write_raw(&mut client, input).await?;
    if close_after {
        client.shutdown().await?;
    }
    task.await.map_err(|_| "connection task failed".into())
}
