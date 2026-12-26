//! Observability of native write-half shutdown failures and grace expiries.
//!
//! A flush or shutdown failure during a graceful close is a degraded close
//! path, so the driver warns with a bounded `error_kind` field and no error
//! text. A close whose grace expires, whether flush or shutdown stalls, warns
//! and increments `wireframe_native_close_grace_expiries_total`; a clean close
//! increments nothing and logs no warning.

use std::{
    io,
    sync::{Arc, Mutex, atomic::AtomicUsize},
    time::Duration,
};

use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};
use tracing_subscriber::fmt::MakeWriter;
use wireframe::{
    adapter::{NativeApp, NativeLimits, PreparedNativeApp},
    metrics::NATIVE_CLOSE_GRACE_EXPIRIES,
};

use super::support::{
    CloseFault,
    CloseFaultIo,
    LineFraming,
    Recorder,
    TestAdapter,
    TestHandler,
    TestResult,
    prepare,
};

/// Prepared native application used by the close-observability tests.
type Prepared = Arc<PreparedNativeApp<TestAdapter, LineFraming, TestHandler>>;

/// Error result type shared by helpers that build a prepared app.
type TestError = Box<dyn std::error::Error + Send + Sync>;

/// The close grace these tests configure; the paused clock expires it at once.
const GRACE: Duration = Duration::from_millis(10);

/// Thread-local buffer capturing formatted warning output.
///
/// A `#[traced_test]` scope is named after the test function, so concurrent
/// `rstest` cases of one table share it and would see each other's warnings.
/// A subscriber installed for this thread alone keeps each case isolated.
#[derive(Clone, Default)]
struct CaptureBuffer {
    /// Shared bytes written by the subscriber.
    buf: Arc<Mutex<Vec<u8>>>,
}

impl CaptureBuffer {
    /// Return the captured output split into lines.
    fn lines(&self) -> Result<Vec<String>, TestError> {
        let guard = self.buf.lock().map_err(|_| "tracing capture poisoned")?;
        Ok(String::from_utf8_lossy(&guard)
            .lines()
            .map(str::to_owned)
            .collect())
    }
}

impl io::Write for CaptureBuffer {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buf
            .lock()
            .map_err(|_| io::Error::other("tracing capture poisoned"))?
            .extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}

impl<'a> MakeWriter<'a> for CaptureBuffer {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer { self.clone() }
}

/// Build a prepared application with a short close grace.
async fn prepare_app() -> Result<Prepared, TestError> {
    let recorder = Recorder::default();
    let adapter = TestAdapter::new(recorder.clone(), Arc::new(AtomicUsize::new(0)));
    let handler = TestHandler::new(recorder);
    let limits = NativeLimits::default().with_close_grace(GRACE);
    let app = NativeApp::new(adapter, LineFraming::default(), handler).with_limits(limits);
    Ok(prepare(app).await?)
}

/// Run one close fault through a prepared app under a local recorder and
/// warning capture.
///
/// The local recorder and subscriber are default for the whole future, so
/// metrics and warnings emitted by the connection task are captured by the
/// returned snapshotter and log lines.
async fn run_close(fault: CloseFault) -> Result<(Snapshotter, Vec<String>), TestError> {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let prepared = prepare_app().await?;
    let capture = CaptureBuffer::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(capture.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .finish();
    let _tracing = tracing::subscriber::set_default(subscriber);
    let _recorder = ::metrics::set_default_local_recorder(&recorder);
    prepared
        .handle_connection_result(CloseFaultIo::new(fault))
        .await?;
    Ok((snapshotter, capture.lines()?))
}

/// Assert `expected` close-grace expiries were counted.
fn check_grace_expiries(snapshotter: &Snapshotter, expected: u64) -> TestResult {
    let count: u64 = snapshotter
        .snapshot()
        .into_vec()
        .into_iter()
        .filter(|(key, ..)| key.key().name() == NATIVE_CLOSE_GRACE_EXPIRIES)
        .filter_map(|(_, _, _, value)| match value {
            DebugValue::Counter(count) => Some(count),
            _ => None,
        })
        .sum();
    if count == expected {
        Ok(())
    } else {
        Err(format!("close grace expiries should count {expected}, got {count}").into())
    }
}

/// Expected warning produced by one close fault.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WarningKind {
    /// No warning at all.
    None,
    /// The flush failed with `BrokenPipe`.
    FlushBrokenPipe,
    /// The shutdown failed with `ConnectionReset`.
    ShutdownConnectionReset,
    /// The close grace expired while flush or shutdown stalled.
    GraceExpired,
}

impl WarningKind {
    /// Warning expected for `fault`.
    const fn for_fault(fault: CloseFault) -> Self {
        match fault {
            CloseFault::Clean => Self::None,
            CloseFault::FlushFails => Self::FlushBrokenPipe,
            CloseFault::ShutdownFails => Self::ShutdownConnectionReset,
            CloseFault::Stalled | CloseFault::ShutdownStalled => Self::GraceExpired,
        }
    }

    /// Close-grace expiries expected for this warning kind.
    const fn expiries(self) -> u64 {
        match self {
            Self::GraceExpired => 1,
            Self::None | Self::FlushBrokenPipe | Self::ShutdownConnectionReset => 0,
        }
    }

    /// Warning message this kind expects, or `None` when no warning is allowed.
    const fn message(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::FlushBrokenPipe | Self::ShutdownConnectionReset => {
                Some("native write-half shutdown failed")
            }
            Self::GraceExpired => Some("native write-half shutdown exceeded its close grace"),
        }
    }

    /// Expected `operation` and `error_kind` fields for a shutdown failure.
    const fn shutdown_fields(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::FlushBrokenPipe => Some(("flush", "BrokenPipe")),
            Self::ShutdownConnectionReset => Some(("shutdown", "ConnectionReset")),
            Self::None | Self::GraceExpired => None,
        }
    }

    /// Whether a shutdown-failure warning is allowed alongside this kind.
    const fn allows_shutdown_failure(self) -> bool {
        matches!(self, Self::FlushBrokenPipe | Self::ShutdownConnectionReset)
    }
}

/// Whether `line` is a write-half shutdown failure warning.
fn is_shutdown_failure_warning(line: &str) -> bool {
    line.contains(" WARN ") && line.contains("native write-half shutdown failed")
}

/// Whether `line` is the warning `kind` expects.
fn matches_warning(line: &str, kind: WarningKind) -> bool {
    let Some(message) = kind.message() else {
        return false;
    };
    let base = line.contains(" WARN ")
        && line.contains(message)
        && line.contains("stage=\"native_shutdown\"")
        && !line.contains("test transport");
    if !base {
        return false;
    }
    match kind.shutdown_fields() {
        Some((operation, error_kind)) => {
            line.contains(&format!("operation=\"{operation}\""))
                && line.contains(&format!("error_kind={error_kind}"))
        }
        None => line.contains("grace_ms=10"),
    }
}

/// Assert the logs contain the warning `kind` expects, or none for `None`.
///
/// A grace expiry is not a shutdown failure, so a stalled close must not also
/// log a shutdown-failure warning.
fn check_close_warning(lines: &[String], kind: WarningKind) -> Result<(), String> {
    if kind == WarningKind::None {
        return lines
            .iter()
            .find(|line| line.contains(" WARN "))
            .map_or(Ok(()), |line| Err(format!("clean close warned: {line}")));
    }
    if !lines.iter().any(|line| matches_warning(line, kind)) {
        return Err(format!("missing warning {kind:?}: {lines:?}"));
    }
    if !kind.allows_shutdown_failure()
        && let Some(line) = lines.iter().find(|line| is_shutdown_failure_warning(line))
    {
        return Err(format!(
            "unexpected shutdown-failure warning for {kind:?}: {line}"
        ));
    }
    Ok(())
}

/// Each close fault produces the warning and expiry count its case requires.
#[rstest::rstest]
#[case::flush_failure(CloseFault::FlushFails)]
#[case::shutdown_failure(CloseFault::ShutdownFails)]
#[case::stalled(CloseFault::Stalled)]
#[case::shutdown_stalled(CloseFault::ShutdownStalled)]
#[case::clean(CloseFault::Clean)]
#[tokio::test(start_paused = true)]
async fn close_faults_warn_and_count_as_expected(#[case] fault: CloseFault) -> TestResult {
    let (snapshotter, lines) = run_close(fault).await?;
    let kind = WarningKind::for_fault(fault);
    if let Err(message) = check_close_warning(&lines, kind) {
        return Err(message.into());
    }
    check_grace_expiries(&snapshotter, kind.expiries())
}
