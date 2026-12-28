//! Test adapter, framing, handler and recorder shared by the driver tests.
//!
//! Line frames encode commands for the test adapter. A shared event log lets
//! tests compare handler calls with completion, abandonment and teardown.

mod capture;
mod echoing;
mod handler;
mod io;

use std::{
    convert::Infallible,
    sync::{
        Arc,
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use bytes::BytesMut;
pub use capture::{CaptureBuffer, names_error_class};
pub use echoing::EchoingLineFraming;
pub use handler::TestHandler;
pub use io::{
    CloseFault,
    CloseFaultIo,
    FailingIo,
    PendingWrite,
    TestResult,
    duplex,
    expect_error,
    prepare,
    read_line,
    write_line,
    write_raw,
};
use wireframe::{
    adapter::{
        AbandonCause,
        ActionSink,
        CloseMode,
        Decoded,
        Disposition,
        FrameLimits,
        NativeAdapter,
        NativeDecoder,
        NativeEncoder,
        NativeFraming,
        Operation,
        OutboundSink,
    },
    app::ConnectionView,
};

/// Shared ordered event log written by adapters, handlers and setup hooks.
#[derive(Clone, Debug, Default)]
pub struct Recorder {
    /// Recorded events in order.
    events: Arc<Mutex<Vec<String>>>,
}

impl Recorder {
    /// Append one event.
    pub fn push(&self, event: impl Into<String>) {
        let mut events = self
            .events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        events.push(event.into());
    }

    /// Return a copy of every recorded event.
    pub fn snapshot(&self) -> Vec<String> {
        self.events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Return whether any event contains `needle`.
    pub fn has(&self, needle: &str) -> bool { self.snapshot().iter().any(|e| e.contains(needle)) }
}

/// One line-delimited inbound or outbound native frame.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TestFrame {
    /// Frame bytes without the trailing newline.
    pub bytes: Vec<u8>,
}

/// Decoder error for malformed line frames.
#[derive(Debug, thiserror::Error)]
#[error("malformed line frame")]
pub struct LineError;

/// Line-delimited decoder: bytes up to `\n` form one frame.
#[derive(Clone, Copy, Debug, Default)]
pub struct LineDecoder;

impl NativeDecoder for LineDecoder {
    type Frame = TestFrame;
    type Error = LineError;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Decoded<TestFrame>, LineError> {
        if src.first() == Some(&b'!') {
            return Err(LineError);
        }
        let Some(pos) = src.iter().position(|byte| *byte == b'\n') else {
            return Ok(Decoded::NeedMoreBytes);
        };
        let mut line = src.split_to(pos + 1);
        let _newline = line.split_off(pos);
        if line.is_empty() {
            return Err(LineError);
        }
        Ok(Decoded::Frame(TestFrame {
            bytes: line.to_vec(),
        }))
    }
}

/// Line-delimited encoder: frame bytes followed by `\n`.
#[derive(Clone, Copy, Debug, Default)]
pub struct LineEncoder;

impl NativeEncoder for LineEncoder {
    type Frame = TestFrame;
    type Error = Infallible;

    fn encode(&mut self, frame: TestFrame, dst: &mut BytesMut) -> Result<(), Infallible> {
        dst.extend_from_slice(&frame.bytes);
        dst.extend_from_slice(b"\n");
        Ok(())
    }
}

/// Framing factory carrying the byte caps under test.
#[derive(Clone, Copy, Debug)]
pub struct LineFraming {
    /// Inbound and outbound caps.
    pub limits: FrameLimits,
}

impl LineFraming {
    /// Build framing with explicit inbound and outbound caps.
    pub fn new(inbound: usize, outbound: usize) -> Self {
        let inbound_cap =
            std::num::NonZeroUsize::new(inbound).unwrap_or(std::num::NonZeroUsize::MIN);
        let outbound_cap =
            std::num::NonZeroUsize::new(outbound).unwrap_or(std::num::NonZeroUsize::MIN);
        Self {
            limits: FrameLimits::new(inbound_cap, outbound_cap),
        }
    }
}

impl Default for LineFraming {
    fn default() -> Self { Self::new(65_536, 65_536) }
}

impl NativeFraming for LineFraming {
    type Inbound = TestFrame;
    type Outbound = TestFrame;
    type Decoder = LineDecoder;
    type Encoder = LineEncoder;

    fn decoder(&self) -> LineDecoder { LineDecoder }

    fn encoder(&self) -> LineEncoder { LineEncoder }

    fn limits(&self) -> FrameLimits { self.limits }
}

/// State produced by a test setup hook.
#[derive(Clone, Debug)]
pub struct TestLent {
    /// Label handlers and the adapter observe.
    pub label: &'static str,
}

/// Request handed to the test handler.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TestRequest {
    /// Reply header the adapter kept out of the request.
    pub header: Vec<u8>,
    /// Payload visible to the handler.
    pub payload: Vec<u8>,
}

/// Completion returned by the test handler.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TestCompletion {
    /// Bytes the adapter turns into its reply.
    pub bytes: Vec<u8>,
}

/// Reply context owned by the shell until completion or abandonment.
#[derive(Debug)]
pub struct ReplyContext {
    /// Header bytes echoed into the reply.
    pub header: Vec<u8>,
    /// Counts drops, so tests can see contexts released without abandon.
    pub drops: Arc<AtomicUsize>,
}

impl Drop for ReplyContext {
    fn drop(&mut self) { self.drops.fetch_add(1, Ordering::Relaxed); }
}

/// Adapter error type.
#[derive(Debug, thiserror::Error)]
pub enum TestAdapterError {
    /// `classify` was asked to fail.
    #[error("classify failed")]
    Classify,
    /// `complete` was asked to fail.
    #[error("complete failed")]
    Complete,
}

/// Per-connection adapter state.
#[derive(Debug)]
pub struct TestState;

/// Test protocol adapter driven by the first byte of each frame.
#[derive(Clone, Debug)]
pub struct TestAdapter {
    /// Shared event log.
    pub recorder: Recorder,
    /// Shared drop counter installed in every reply context.
    pub drops: Arc<AtomicUsize>,
}

impl TestAdapter {
    /// Build an adapter recording into `recorder`.
    pub fn new(recorder: Recorder, drops: Arc<AtomicUsize>) -> Self { Self { recorder, drops } }

    /// Build a dispatch action for `payload`.
    fn dispatch(&self, payload: &[u8], actions: &mut ActionSink<'_, Self>) {
        self.dispatch_named(payload, payload, actions);
    }

    /// Build a dispatch action with distinct request and reply-context headers.
    fn dispatch_named(&self, header: &[u8], payload: &[u8], actions: &mut ActionSink<'_, Self>) {
        let request = TestRequest {
            header: header.to_vec(),
            payload: payload.to_vec(),
        };
        actions.dispatch(
            request,
            ReplyContext {
                header: header.to_vec(),
                drops: Arc::clone(&self.drops),
            },
        );
    }
}

impl NativeAdapter for TestAdapter {
    type Inbound = TestFrame;
    type Outbound = TestFrame;
    type Request = TestRequest;
    type Completion = TestCompletion;
    type ReplyContext = ReplyContext;
    type State = TestState;
    type Error = TestAdapterError;

    fn open(&self, connection: &ConnectionView<'_>) -> TestState {
        let lent = connection.state::<TestLent>().map(|lent| lent.label);
        self.recorder.push(format!(
            "open:conn={:?}:lent={lent:?}",
            connection.connection_id()
        ));
        TestState
    }

    fn classify(
        &self,
        _state: &mut TestState,
        frame: TestFrame,
        actions: &mut ActionSink<'_, Self>,
    ) -> Result<(), TestAdapterError> {
        let command = frame.bytes.first().copied().unwrap_or(0);
        self.recorder.push(format!("classify:{command}"));
        let payload = frame.bytes.get(1..).unwrap_or_default();
        match command {
            b'C' => actions.send_control(TestFrame {
                bytes: b"CTRL".to_vec(),
            }),
            b'D' => self.dispatch(payload, actions),
            b'M' => {
                actions.send_control(TestFrame {
                    bytes: b"CTRL".to_vec(),
                });
                self.dispatch(payload, actions);
            }
            b'B' => {
                let count = usize::from(
                    frame
                        .bytes
                        .get(1)
                        .copied()
                        .unwrap_or(b'0')
                        .saturating_sub(b'0'),
                );
                let body = frame.bytes.get(2..).unwrap_or_default();
                for _ in 0..count {
                    self.dispatch(body, actions);
                }
            }
            b'Q' => actions.close(CloseMode::Graceful),
            b'X' => actions.close(CloseMode::Immediate),
            b'A' => {
                actions.close(CloseMode::Graceful);
                self.dispatch(payload, actions);
            }
            b'Z' => return Err(TestAdapterError::Classify),
            b'P' => panic_requested("classify panic requested"),
            b'T' => {
                self.dispatch(payload, actions);
                panic_requested("classify panic after dispatch requested");
            }
            b'W' => {
                // Two pending contexts: the first makes the handler panic, the
                // second makes the adapter's `abandon` panic.
                self.dispatch_named(b"PANIC", b"PANIC", actions);
                self.dispatch_named(b"APANIC", b"APANIC", actions);
            }
            b'V' => {
                // The first completion closes the connection while the second
                // context stays pending; abandoning it panics with no earlier
                // processing panic.
                self.dispatch_named(b"APANIC", b"CLOSE", actions);
                self.dispatch_named(b"APANIC", b"CLOSE", actions);
            }
            _ => {}
        }
        Ok(())
    }

    // @codescene(disable:"Excess Number of Function Arguments") `NativeAdapter::complete` takes
    // the four contract inputs plus `&self`; the signature is prescribed by the approved
    // native adapter contract. (2026-12-24)
    fn complete(
        &self,
        _state: &mut TestState,
        operation: Operation<ReplyContext>,
        completion: TestCompletion,
        out: &mut OutboundSink<'_, TestFrame>,
    ) -> Result<Disposition, TestAdapterError> {
        let (ticket, mut context) = operation.into_parts();
        self.recorder.push(format!("complete:{ticket:?}"));
        if completion.bytes == b"CPANIC" {
            panic_requested("complete panic requested");
        }
        if completion.bytes == b"ERR" {
            return Err(TestAdapterError::Complete);
        }
        let mut bytes = std::mem::take(&mut context.header);
        bytes.extend_from_slice(b":");
        bytes.extend_from_slice(&completion.bytes);
        out.send(TestFrame { bytes });
        if completion.bytes == b"CLOSE" {
            return Ok(Disposition::Close(CloseMode::Graceful));
        }
        Ok(Disposition::Continue)
    }

    fn abandon(
        &self,
        _state: &mut TestState,
        operation: Operation<ReplyContext>,
        cause: AbandonCause,
    ) {
        let (ticket, context) = operation.into_parts();
        if context.header.starts_with(b"APANIC") {
            panic_requested("abandon panic requested");
        }
        self.recorder.push(format!(
            "abandon:{ticket:?}:{}:{cause}",
            String::from_utf8_lossy(&context.header)
        ));
    }
}

/// Trigger a scripted panic outside a `Result`-returning method.
///
/// The test adapter deliberately panics while returning `Result` to exercise
/// the shell's panic recovery; funnelling it through a `!` helper keeps
/// `clippy::panic_in_result_fn` out of the fixture methods.
pub(super) fn panic_requested(message: &str) -> ! {
    panic!("{message}");
}
