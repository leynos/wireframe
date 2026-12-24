//! Shared helpers for the toy integration tests.
//!
//! Fixtures are hand-authored hex text under `tests/data`; they are parsed
//! here and never produced by a toy encoder. The socket helpers bound every
//! exchange with the same deadline so a regression fails instead of hanging,
//! and byte comparisons print a diff.

use std::{net::SocketAddr, sync::Mutex, time::Duration};

use camino::Utf8PathBuf;
use cap_std::{ambient_authority, fs_utf8::Dir};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::{sleep, timeout},
};
use wireframe_testing::TestResult;
use wireframe_toys::modbus::handler::{ModbusObservation, ModbusObserver};

/// Deadline applied to every loopback read or write.
pub(crate) const IO_TIMEOUT: Duration = Duration::from_secs(5);

/// Delay that lets the server observe the first half of a split request.
pub(crate) const SPLIT_DELAY: Duration = Duration::from_millis(20);

/// How long a test waits to prove the server writes nothing.
pub(crate) const SILENCE_WINDOW: Duration = Duration::from_millis(150);

/// Load a hex fixture from `tests/data`.
pub(crate) fn fixture(relative: &str) -> TestResult<Vec<u8>> {
    let tests = Utf8PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("data");
    let root = Dir::open_ambient_dir(&tests, ambient_authority())?;
    let (folder, filename) = relative
        .split_once('/')
        .ok_or_else(|| format!("fixture path must name a folder: {relative}"))?;
    let dir = root.open_dir(folder)?;
    let text = dir.read_to_string(filename)?;
    parse_hex(&text)
}

/// Parse whitespace-separated two-digit hex bytes, ignoring `#` comments.
fn parse_hex(text: &str) -> TestResult<Vec<u8>> {
    let mut bytes = Vec::new();
    for line in text.lines() {
        let content = line.split('#').next().unwrap_or_default();
        for token in content.split_whitespace() {
            if token.len() != 2 {
                return Err(format!("hex byte must have two digits: {token:?}").into());
            }
            let byte = u8::from_str_radix(token, 16)
                .map_err(|error| format!("invalid hex byte {token:?}: {error}"))?;
            bytes.push(byte);
        }
    }
    Ok(bytes)
}

/// Connect to `addr` within the shared deadline.
pub(crate) async fn connect(addr: SocketAddr) -> TestResult<TcpStream> {
    let stream = timeout(IO_TIMEOUT, TcpStream::connect(addr)).await??;
    Ok(stream)
}

/// Write `bytes` and flush within the shared deadline.
pub(crate) async fn send(stream: &mut TcpStream, bytes: &[u8]) -> TestResult {
    timeout(IO_TIMEOUT, async {
        stream.write_all(bytes).await?;
        stream.flush().await
    })
    .await??;
    Ok(())
}

/// Wait briefly before sending the second half of a split request.
pub(crate) async fn pause_for_split() { sleep(SPLIT_DELAY).await; }

/// Read exactly `len` bytes within the shared deadline.
pub(crate) async fn read_exact(stream: &mut TcpStream, len: usize) -> TestResult<Vec<u8>> {
    let mut buf = vec![0_u8; len];
    timeout(IO_TIMEOUT, stream.read_exact(&mut buf)).await??;
    Ok(buf)
}

/// Read until the peer closes the connection.
pub(crate) async fn read_to_end(stream: &mut TcpStream) -> TestResult<Vec<u8>> {
    let mut buf = Vec::new();
    timeout(IO_TIMEOUT, stream.read_to_end(&mut buf)).await??;
    Ok(buf)
}

/// Fail unless the server writes nothing for [`SILENCE_WINDOW`].
pub(crate) async fn expect_silence(stream: &mut TcpStream) -> TestResult {
    let mut buf = [0_u8; 1];
    match timeout(SILENCE_WINDOW, stream.read(&mut buf)).await {
        Err(_) => Ok(()),
        Ok(Ok(0)) => Err("connection closed while expecting silence".into()),
        Ok(Ok(_)) => Err("server wrote bytes while silence was expected".into()),
        Ok(Err(error)) => Err(format!("read failed while expecting silence: {error}").into()),
    }
}

/// Compare two byte buffers and return a readable diff on mismatch.
pub(crate) fn assert_bytes_equal(actual: &[u8], expected: &[u8]) -> TestResult {
    if actual == expected {
        return Ok(());
    }
    let difference = pretty_assertions::Comparison::new(&expected, &actual);
    Err(format!("byte mismatch:\n{difference}").into())
}

/// Observer that records every Modbus handler observation.
#[derive(Default)]
pub(crate) struct RecordingObserver {
    /// Observations in arrival order.
    observations: Mutex<Vec<ModbusObservation>>,
}

impl RecordingObserver {
    /// Snapshot the observations recorded so far.
    pub(crate) fn observations(&self) -> TestResult<Vec<ModbusObservation>> {
        let guard = self
            .observations
            .lock()
            .map_err(|_| "observation recorder poisoned")?;
        Ok(guard.clone())
    }
}

impl ModbusObserver for RecordingObserver {
    fn observe(&self, observation: ModbusObservation) {
        if let Ok(mut guard) = self.observations.lock() {
            guard.push(observation);
        }
    }
}

/// Owns a spawned toy binary and kills it when the test ends.
pub(crate) struct ToyProcess {
    /// Child server process.
    child: std::process::Child,
}

impl Drop for ToyProcess {
    fn drop(&mut self) {
        if let Err(_error) = self.child.kill() {
            // The process has already exited; there is nothing left to stop.
        }
        if let Err(_error) = self.child.wait() {
            // A failed wait cannot leave a running process behind after kill.
        }
    }
}

/// Reserve an unused loopback address for a toy binary to bind.
pub(crate) fn reserve_addr() -> TestResult<SocketAddr> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    drop(listener);
    Ok(addr)
}

/// Start a toy binary with a cleared environment and only `SERVER_ADDR`.
pub(crate) fn start_binary(program: &str, addr: SocketAddr) -> TestResult<ToyProcess> {
    let child = std::process::Command::new(program)
        .env_clear()
        .env("SERVER_ADDR", addr.to_string())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    Ok(ToyProcess { child })
}

/// Connect to a starting binary, retrying until the shared deadline.
pub(crate) async fn connect_with_retry(addr: SocketAddr) -> TestResult<TcpStream> {
    let deadline = std::time::Instant::now() + IO_TIMEOUT;
    loop {
        match timeout(Duration::from_millis(200), TcpStream::connect(addr)).await {
            Ok(Ok(stream)) => return Ok(stream),
            _ if std::time::Instant::now() >= deadline => {
                return Err(format!("toy binary did not listen on {addr}").into());
            }
            _ => sleep(Duration::from_millis(25)).await,
        }
    }
}
