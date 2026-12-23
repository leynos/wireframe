//! BDD fixture for the unknown-identifier fallback route.
//!
//! Drives a real `WireframeApp` over an in-process duplex stream so scenarios
//! can observe what a fallback receives, which reply frames reach the client,
//! and whether an unmatched identifier without a fallback is logged and
//! dropped while the connection keeps serving.

use std::{
    fmt,
    future::Future,
    io,
    sync::{Arc, Mutex},
    time::Duration,
};

use rstest::fixture;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, DuplexStream},
    time::timeout,
};
use wireframe::{
    app::{Envelope, Packet, ResponseHandler, WireframeApp},
    correlation::CorrelatableFrame,
    response::Response,
    serializer::{BincodeSerializer, Serializer},
    test_helpers::JoinOutcome,
};
use wireframe_testing::LoggerHandle;
pub use wireframe_testing::TestResult;

/// Route identifier of the control route present in every scenario app.
pub const CONTROL_ROUTE: u32 = 1;
/// Identifier no scenario app registers a route for.
pub const UNKNOWN_ROUTE: u32 = 9_001;
/// Window in which a silent fallback must produce no frame.
const SETTLE_WAIT: Duration = Duration::from_millis(200);
/// Bound for any step that must complete on its own.
const STEP_WAIT: Duration = Duration::from_secs(2);

/// What the started application does with an unmatched identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FallbackMode {
    /// A fallback replies to the unmatched identifier.
    Replying,
    /// A fallback returns `Response::Empty`.
    Empty,
    /// No fallback is registered.
    None,
}

/// A request observed by the fallback handler.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeenRequest {
    /// Original message identifier.
    pub id: u32,
    /// Original correlation identifier.
    pub correlation_id: Option<u64>,
    /// Original payload bytes.
    pub payload: Vec<u8>,
}

/// BDD world that drives the fallback contract over a duplex connection.
pub struct FallbackWorld {
    runtime: Option<tokio::runtime::Runtime>,
    runtime_error: Option<String>,
    client: Option<DuplexStream>,
    server: Option<super::server_guard::ConnectionGuard>,
    seen: Arc<Mutex<Vec<SeenRequest>>>,
    logger: Option<LoggerHandle>,
    server_outcome: Option<String>,
}

impl fmt::Debug for FallbackWorld {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FallbackWorld")
            .field("client_initialized", &self.client.is_some())
            .field("server_outcome", &self.server_outcome)
            .finish_non_exhaustive()
    }
}

impl Default for FallbackWorld {
    fn default() -> Self {
        match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => Self::new(Some(runtime), None),
            Err(error) => Self::new(None, Some(format!("failed to create runtime: {error}"))),
        }
    }
}

impl FallbackWorld {
    fn new(runtime: Option<tokio::runtime::Runtime>, runtime_error: Option<String>) -> Self {
        Self {
            runtime,
            runtime_error,
            client: None,
            server: None,
            seen: Arc::new(Mutex::new(Vec::new())),
            logger: None,
            server_outcome: None,
        }
    }

    fn runtime(&self) -> TestResult<&tokio::runtime::Runtime> {
        self.runtime.as_ref().ok_or_else(|| {
            self.runtime_error
                .clone()
                .unwrap_or_else(|| "runtime unavailable".to_owned())
                .into()
        })
    }

    fn block_on<F, T>(&self, future: F) -> TestResult<T>
    where
        F: Future<Output = T>,
    {
        if tokio::runtime::Handle::try_current().is_ok() {
            return Err("nested Tokio runtime detected in fallback fixture".into());
        }
        Ok(self.runtime()?.block_on(future))
    }

    /// Start the application in `mode` and spawn its connection.
    ///
    /// # Errors
    ///
    /// Returns an error if the app cannot be built or the runtime is missing.
    #[expect(
        deprecated,
        reason = "the fixture covers the legacy builder connection API"
    )]
    pub fn start(&mut self, mode: FallbackMode) -> TestResult {
        let previous = self.server.take();
        if let Some(guard) = previous {
            match self.block_on(guard.abort_and_join())? {
                Ok(Some(Err(error))) => {
                    return Err(format!("previous server task failed: {error}").into());
                }
                Ok(_) => {}
                Err(error) => {
                    return Err(format!("previous server task panicked: {error}").into());
                }
            }
        }
        let app = build_app(mode, Arc::clone(&self.seen))?;
        let (client, server_stream) = tokio::io::duplex(4096);
        let server = super::server_guard::guard_connection(
            self.runtime()?
                .spawn(async move { app.handle_connection_result(server_stream).await }),
        );
        self.client = Some(client);
        self.server = Some(server);
        self.server_outcome = None;
        if mode == FallbackMode::None {
            // Hold the global logger for the whole scenario so a concurrent
            // test cannot clear the warning this scenario asserts.
            let mut log = LoggerHandle::new();
            log.clear();
            self.logger = Some(log);
        }
        Ok(())
    }

    /// Send one request envelope carrying `payload`.
    ///
    /// # Errors
    ///
    /// Returns an error if the client is missing, the envelope cannot be
    /// serialized, or the write fails.
    pub fn send_request(&mut self, id: u32, correlation_id: u64, payload: &[u8]) -> TestResult {
        let envelope = Envelope::new(id, Some(correlation_id), payload.to_vec());
        let framed = transport_frame(&BincodeSerializer.serialize(&envelope)?)?;
        let mut client = self.client.take().ok_or("client not initialized")?;
        let result = self.block_on(async {
            client.write_all(&framed).await?;
            client.flush().await
        });
        self.client = Some(client);
        result??;
        // Let the connection task observe and dispatch the frame before the
        // next step inspects its effects.
        self.block_on(async {
            for _ in 0..8 {
                tokio::task::yield_now().await;
            }
        })?;
        Ok(())
    }

    /// Read one reply frame and return its decoded envelope.
    ///
    /// # Errors
    ///
    /// Returns an error if the frame does not arrive, the connection closes,
    /// or the frame does not decode.
    pub fn read_reply(&mut self) -> TestResult<Envelope> {
        let mut client = self.client.take().ok_or("client not initialized")?;
        let result = self.block_on(async { timeout(STEP_WAIT, read_frame(&mut client)).await });
        self.client = Some(client);
        let frame = result?.map_err(|_| "the reply did not arrive".to_owned())??;
        let (envelope, _): (Envelope, usize) = BincodeSerializer.deserialize(&frame)?;
        Ok(envelope)
    }

    /// Assert that no reply frame arrives within the settle window.
    ///
    /// # Errors
    ///
    /// Returns an error if a frame arrives or the connection fails.
    pub fn expect_no_reply(&mut self) -> TestResult {
        let mut client = self.client.take().ok_or("client not initialized")?;
        // Read one byte rather than a whole frame: a partial frame must fail
        // the silence check instead of stalling inside the length prefix and
        // being reported as a quiet window.
        let result = self.block_on(async { timeout(SETTLE_WAIT, client.read_u8()).await });
        self.client = Some(client);
        match result? {
            Err(_) => Ok(()),
            Ok(Ok(byte)) => Err(format!("expected no reply, but received byte {byte:#04x}").into()),
            Ok(Err(error)) => Err(format!("the connection failed while silent: {error}").into()),
        }
    }

    /// Return every request the fallback observed.
    ///
    /// # Errors
    ///
    /// Returns an error if the recorder was poisoned.
    pub fn seen(&self) -> TestResult<Vec<SeenRequest>> {
        self.seen
            .lock()
            .map(|guard| guard.to_vec())
            .map_err(|_| "the fallback recorder was poisoned".into())
    }

    /// Assert the expected warning was logged for the unmatched identifier.
    ///
    /// # Errors
    ///
    /// Returns an error if the warning is absent.
    pub fn expect_unknown_warning(&mut self) -> TestResult {
        let Some(log) = self.logger.as_mut() else {
            return Err("the scenario did not capture a log".into());
        };
        while let Some(record) = log.pop() {
            if is_unknown_warning(&record, UNKNOWN_ROUTE, 42) {
                return Ok(());
            }
        }
        Err("the unmatched identifier should be logged with its identity".into())
    }

    /// Close the client side and prove the connection ended without error.
    ///
    /// # Errors
    ///
    /// Returns an error if the server task cannot be awaited or reported an
    /// error.
    pub fn close_connection(&mut self) -> TestResult {
        self.client = None;
        let Some(server) = self.server.take() else {
            return Err("server not initialized".into());
        };
        let outcome = self.block_on(server.join_within(STEP_WAIT))?;
        match outcome {
            JoinOutcome::Finished(Ok(())) => {
                self.server_outcome = Some("ok".to_owned());
                Ok(())
            }
            JoinOutcome::Finished(Err(error)) => {
                self.server_outcome = Some(format!("connection error: {error}"));
                Err(format!("the connection ended with an error: {error}").into())
            }
            JoinOutcome::Failed(join_error) => {
                self.server_outcome = Some(format!("server task failed: {join_error}"));
                Err(format!("the server task failed: {join_error}").into())
            }
            JoinOutcome::TimedOut => Err("the server did not finish within the step bound".into()),
        }
    }
}

/// Return whether `record` is the no-handler warning for an identifier.
fn is_unknown_warning(record: &logtest::Record, message_id: u32, correlation_id: u64) -> bool {
    record.level() == log::Level::Warn
        && record.args().contains("no handler for message id")
        && record.args().contains(&format!("message_id={message_id}"))
        && record
            .args()
            .contains(&format!("correlation_id=Some({correlation_id})"))
}

/// Build the scenario application.
fn build_app(mode: FallbackMode, seen: Arc<Mutex<Vec<SeenRequest>>>) -> TestResult<WireframeApp> {
    let control: ResponseHandler<Envelope> = Arc::new(|request: &Envelope, _| {
        let reply = Envelope::new(request.id(), request.correlation_id(), b"known".to_vec());
        Box::pin(async move { Response::Single(reply) })
    });
    let app = WireframeApp::new()?.route_response(CONTROL_ROUTE, control)?;
    match mode {
        FallbackMode::Replying => Ok(app.fallback(recording_fallback(seen, false))),
        FallbackMode::Empty => Ok(app.fallback(recording_fallback(seen, true))),
        FallbackMode::None => Ok(app),
    }
}

/// A fallback that records its request and replies (`empty` selects silence).
fn recording_fallback(
    seen: Arc<Mutex<Vec<SeenRequest>>>,
    empty: bool,
) -> ResponseHandler<Envelope> {
    Arc::new(move |request: &Envelope, _| {
        if let Ok(mut records) = seen.lock() {
            records.push(SeenRequest {
                id: request.id(),
                correlation_id: request.correlation_id(),
                payload: request.payload_bytes().to_vec(),
            });
        }
        let reply = Envelope::new(request.id(), request.correlation_id(), b"unknown".to_vec());
        Box::pin(async move {
            if empty {
                Response::Empty
            } else {
                Response::Single(reply)
            }
        })
    })
}

/// Prefix serialized envelope bytes with their transport length.
#[expect(
    clippy::big_endian_bytes,
    reason = "the runtime length prefix is a 4-byte big-endian length"
)]
fn transport_frame(envelope: &[u8]) -> TestResult<Vec<u8>> {
    let len = u32::try_from(envelope.len()).map_err(|_| "frame too large")?;
    let mut framed = Vec::with_capacity(envelope.len() + 4);
    framed.extend_from_slice(&len.to_be_bytes());
    framed.extend_from_slice(envelope);
    Ok(framed)
}

/// Read one length-delimited frame from the client side.
#[expect(
    clippy::big_endian_bytes,
    reason = "the runtime length prefix is a 4-byte big-endian length"
)]
async fn read_frame(client: &mut DuplexStream) -> io::Result<Vec<u8>> {
    let mut len = [0u8; 4];
    client.read_exact(&mut len).await?;
    let mut payload = vec![0u8; u32::from_be_bytes(len) as usize];
    client.read_exact(&mut payload).await?;
    Ok(payload)
}

/// Construct the fallback world used by these scenarios.
///
/// # Errors
///
/// Returns an error if the scenario runtime is unavailable.
#[fixture]
pub fn fallback_world() -> TestResult<FallbackWorld> {
    let world = FallbackWorld::default();
    world.runtime()?;
    Ok(world)
}

impl Drop for FallbackWorld {
    fn drop(&mut self) {
        super::server_guard::abort_connection(self.runtime.as_ref(), self.server.take());
    }
}

#[cfg(test)]
mod tests {
    //! Compile-time guard: the fixture's request type stays comparison-ready.

    use super::SeenRequest;

    #[test]
    fn seen_request_is_comparable() {
        let request = SeenRequest {
            id: 1,
            correlation_id: Some(2),
            payload: vec![3],
        };
        assert_eq!(
            request.clone(),
            request,
            "a recorded request should compare equal to its clone"
        );
    }
}
