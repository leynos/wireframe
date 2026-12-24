//! Real-socket fixture for the native adapter BDD scenarios.
//!
//! The world owns one toy server and one peer connection, loads the
//! hand-authored fixtures from `crates/wireframe-toys/tests/data`, and
//! captures warning-and-above tracing output for the current test thread.

use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
};

use camino::Utf8PathBuf;
use cap_std::{ambient_authority, fs_utf8::Dir};
use rstest::fixture;
use tokio::{net::TcpStream, time::Duration};
use wireframe_testing::{RunningWireframeServer, TestResult};
use wireframe_toys::modbus::handler::{ModbusObservation, ModbusObserver};

/// Deadline applied to every loopback read or write.
const IO_TIMEOUT: Duration = Duration::from_secs(5);

/// Window used to prove the server writes nothing.
const SILENCE_WINDOW: Duration = Duration::from_millis(150);

/// Formatted tracing output captured at warning level and above.
#[derive(Clone, Debug)]
struct CaptureWriter {
    /// Shared buffer receiving formatted output.
    buf: Arc<Mutex<Vec<u8>>>,
}

impl CaptureWriter {
    /// Build a writer over `buf`.
    fn new(buf: Arc<Mutex<Vec<u8>>>) -> Self { Self { buf } }
}

impl std::io::Write for CaptureWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.buf
            .lock()
            .map_err(|error| std::io::Error::other(error.to_string()))?
            .extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CaptureWriter {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer { self.clone() }
}

/// One parsed Hotline frame received by the peer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HotlineFrame {
    /// Whether the frame carried the reply marker.
    pub is_reply: bool,
    /// Transaction type field.
    pub transaction_type: u16,
    /// Transaction identifier field.
    pub transaction_id: u32,
    /// Reply status or error field.
    pub error_code: u32,
}

/// Recorder of handler-visible Modbus observations.
#[derive(Default)]
struct RecordingObserver {
    /// Observations in arrival order.
    observations: Mutex<Vec<ModbusObservation>>,
}

impl ModbusObserver for RecordingObserver {
    fn observe(&self, observation: ModbusObservation) {
        if let Ok(mut guard) = self.observations.lock() {
            guard.push(observation);
        }
    }
}

/// Scenario-owned servers, peer connection and captured output.
pub struct NativeAdapterWorld {
    /// Running toy server, if started.
    server: Option<RunningWireframeServer>,
    /// Connected peer, if started.
    stream: Option<TcpStream>,
    /// Peer address recorded when the connection opened.
    peer_addr: Option<SocketAddr>,
    /// Reply frames read so far, in order.
    replies: Vec<Vec<u8>>,
    /// Parsed Hotline frames read so far, in order.
    frames: Vec<HotlineFrame>,
    /// Output read until the peer closed, if read.
    closed_output: Option<Vec<u8>>,
    /// Whether silence was checked after an unmatched frame.
    silence_checked: bool,
    /// Handler observation recorder.
    observer: Arc<RecordingObserver>,
    /// Captured warning-level tracing output.
    captured: Arc<Mutex<Vec<u8>>>,
    /// Thread-local tracing subscriber guard.
    _tracing_guard: tracing::subscriber::DefaultGuard,
}

/// Create a fresh scenario world with its own warning capture.
#[fixture]
pub fn native_adapter_world() -> NativeAdapterWorld {
    let captured = Arc::new(Mutex::new(Vec::new()));
    let writer = CaptureWriter::new(Arc::clone(&captured));
    let subscriber = tracing_subscriber::fmt()
        .with_writer(writer)
        .with_level(true)
        .with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    NativeAdapterWorld {
        server: None,
        stream: None,
        peer_addr: None,
        replies: Vec::new(),
        frames: Vec::new(),
        closed_output: None,
        silence_checked: false,
        observer: Arc::new(RecordingObserver::default()),
        captured,
        _tracing_guard: guard,
    }
}

/// Load a hex fixture from the toys data directory.
fn fixture(relative: &str) -> TestResult<Vec<u8>> {
    let root_path =
        Utf8PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("crates/wireframe-toys/tests/data");
    let root = Dir::open_ambient_dir(&root_path, ambient_authority())?;
    let (folder, filename) = relative
        .split_once('/')
        .ok_or_else(|| format!("fixture path must name a folder: {relative}"))?;
    let dir = root.open_dir(folder)?;
    let text = dir.read_to_string(filename)?;
    let mut bytes = Vec::new();
    for line in text.lines() {
        let content = line.split('#').next().unwrap_or_default();
        for token in content.split_whitespace() {
            let byte = u8::from_str_radix(token, 16)
                .map_err(|error| format!("invalid hex byte {token:?}: {error}"))?;
            bytes.push(byte);
        }
    }
    Ok(bytes)
}

mod methods;
