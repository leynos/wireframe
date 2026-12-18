//! BDD fixture for streaming request-body dispatch.
//!
//! Drives a real `WireframeApp` over an in-process duplex stream so scenarios
//! can observe what a streaming handler receives, when a parked buffered
//! message is dispatched, and which reply frames reach the client.

mod asserts;
mod frames;
mod handlers;

use std::{fmt, future::Future, io, num::NonZeroUsize, sync::Arc, time::Duration};

pub use frames::ContinuationSpec;
use handlers::{build_buffered_handler, build_streaming_handler};
use rstest::fixture;
use tokio::{
    io::DuplexStream,
    sync::{Semaphore, mpsc},
    time::timeout,
};
use wireframe::{
    app::{Envelope, Handler, StreamingHandler, WireframeApp},
    fragment::FragmentationConfig,
    test_helpers::{self, JoinOutcome},
};
pub use wireframe_testing::TestResult;

/// Route identifier for the streaming handler.
pub const STREAM_ROUTE: u32 = 90;
/// Route identifier for the buffered handler.
pub const BUFFERED_ROUTE: u32 = 91;
/// Correlation identifier carried by every test envelope.
const CORRELATION_ID: Option<u64> = Some(5);
/// Per-connection frame budget.
const BUFFER_CAPACITY: usize = 512;
/// Inbound read timeout, short enough that a paused header is noticed quickly.
const READ_TIMEOUT_MS: u64 = 100;
/// Longest a single assertion waits for handler activity.
const COLLECT_TIMEOUT_MS: u64 = 400;

/// What the streaming handler does with its body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandlerMode {
    /// Read every chunk and reply when the body ends.
    Consume,
    /// Wait for a release signal before reading any chunk.
    Hold,
    /// Return immediately without reading the body.
    Abandon,
}

/// One observation reported by a route handler.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DispatchEvent {
    /// The streaming handler received a body chunk.
    Chunk {
        /// Chunk bytes.
        body: Vec<u8>,
    },
    /// The streaming handler's body ended with an error.
    Error {
        /// Error kind reported on the body stream.
        kind: io::ErrorKind,
    },
    /// The streaming handler read the body to its end.
    Completed,
    /// The buffered handler received a complete payload.
    Buffered {
        /// Dispatched payload bytes.
        body: Vec<u8>,
    },
}

/// BDD world that drives streaming dispatch over a duplex connection.
pub struct StreamingDispatchWorld {
    runtime: Option<tokio::runtime::Runtime>,
    runtime_error: Option<String>,
    client: Option<DuplexStream>,
    server: Option<super::server_guard::ConnectionGuard>,
    events: Option<mpsc::UnboundedReceiver<DispatchEvent>>,
    observed: Vec<DispatchEvent>,
    /// Number of observed chunks already matched by an assertion.
    ///
    /// Chunk assertions are positional: the handler must receive the chunks in
    /// the order a scenario expects, so each one advances this cursor rather
    /// than searching the whole history.
    chunks_seen: usize,
    gate: Option<Arc<Semaphore>>,
    pending: Vec<u8>,
    replies: Vec<Vec<u8>>,
    server_outcome: Option<String>,
}

impl fmt::Debug for StreamingDispatchWorld {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StreamingDispatchWorld")
            .field("client_initialized", &self.client.is_some())
            .field("observed_events", &self.observed.len())
            .field("chunks_seen", &self.chunks_seen)
            .field("pending_bytes", &self.pending.len())
            .field("replies", &self.replies.len())
            .field("server_outcome", &self.server_outcome)
            .finish_non_exhaustive()
    }
}

impl Default for StreamingDispatchWorld {
    fn default() -> Self {
        match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => Self::with_runtime(runtime),
            Err(error) => {
                let mut world = Self::with_runtime_placeholder();
                world.runtime_error = Some(format!("failed to create runtime: {error}"));
                world
            }
        }
    }
}

impl StreamingDispatchWorld {
    fn with_runtime(runtime: tokio::runtime::Runtime) -> Self {
        Self {
            runtime: Some(runtime),
            runtime_error: None,
            client: None,
            server: None,
            events: None,
            observed: Vec::new(),
            chunks_seen: 0,
            gate: None,
            pending: Vec::new(),
            replies: Vec::new(),
            server_outcome: None,
        }
    }

    fn with_runtime_placeholder() -> Self {
        Self {
            runtime: None,
            runtime_error: None,
            client: None,
            server: None,
            events: None,
            observed: Vec::new(),
            chunks_seen: 0,
            gate: None,
            pending: Vec::new(),
            replies: Vec::new(),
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
            return Err("nested Tokio runtime detected in streaming dispatch fixture".into());
        }
        Ok(self.runtime()?.block_on(future))
    }

    /// Start the app with the given handler mode and optional assembly timeout.
    ///
    /// # Errors
    ///
    /// Returns an error if the app, its routes, or the runtime cannot be built.
    #[expect(
        deprecated,
        reason = "fixture covers the legacy builder connection API"
    )]
    pub fn start(&mut self, mode: HandlerMode, timeout_ms: Option<u64>) -> TestResult {
        if let Some(previous) = self.server.take() {
            let runtime = self.runtime()?;
            match runtime.block_on(previous.abort_and_join()) {
                Ok(Some(Err(error))) => {
                    return Err(format!("previous server task failed: {error}").into());
                }
                Ok(_) => {}
                Err(error) => {
                    return Err(format!("previous server task panicked: {error}").into());
                }
            }
        }
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let gate = Arc::new(Semaphore::new(0));

        let streaming = build_streaming_handler(mode, gate.clone(), events_tx.clone());
        let buffered = build_buffered_handler(events_tx);

        let app = build_app(buffered, streaming, timeout_ms)?;

        let (client, server_stream) = tokio::io::duplex(4096);
        let server = super::server_guard::guard_connection(
            self.runtime()?
                .spawn(async move { app.handle_connection_result(server_stream).await }),
        );

        self.client = Some(client);
        self.server = Some(server);
        self.events = Some(events_rx);
        self.gate = Some(gate);
        self.observed.clear();
        self.chunks_seen = 0;
        self.pending.clear();
        self.replies.clear();
        self.server_outcome = None;
        Ok(())
    }

    /// Start with a handler that consumes its body.
    ///
    /// # Errors
    ///
    /// See [`start`](Self::start).
    pub fn start_consuming(&mut self) -> TestResult { self.start(HandlerMode::Consume, None) }

    /// Start with a handler that waits for a release signal.
    ///
    /// # Errors
    ///
    /// See [`start`](Self::start).
    pub fn start_holding(&mut self) -> TestResult { self.start(HandlerMode::Hold, None) }

    /// Start with a handler that returns without reading its body.
    ///
    /// # Errors
    ///
    /// See [`start`](Self::start).
    pub fn start_abandoning(&mut self) -> TestResult { self.start(HandlerMode::Abandon, None) }

    /// Start with a short assembly timeout.
    ///
    /// # Errors
    ///
    /// See [`start`](Self::start).
    pub fn start_with_timeout(&mut self, millis: u64) -> TestResult {
        self.start(HandlerMode::Consume, Some(millis))
    }

    /// Close the client side and await the server task.
    ///
    /// # Errors
    ///
    /// Returns an error if the server task cannot be awaited.
    pub fn close_connection(&mut self) -> TestResult {
        self.client = None;
        let Some(server) = self.server.take() else {
            return Err("server not initialized".into());
        };
        let outcome = self.block_on(server.join_within(super::server_guard::STEP_TIMEOUT))?;
        match outcome {
            JoinOutcome::Finished(Ok(())) => {
                self.server_outcome = Some("ok".to_owned());
                self.collect_events_for(Duration::from_millis(COLLECT_TIMEOUT_MS))
            }
            JoinOutcome::Finished(Err(error)) => {
                self.server_outcome = Some(format!("connection error: {error}"));
                Ok(())
            }
            JoinOutcome::Failed(join_error) => {
                self.server_outcome = Some(format!("server task failed: {join_error}"));
                Ok(())
            }
            JoinOutcome::TimedOut => Err("server did not finish within two seconds".into()),
        }
    }

    fn take_client(&mut self) -> Option<DuplexStream> { self.client.take() }

    fn restore_client(&mut self, client: DuplexStream) { self.client = Some(client); }

    fn server_is_open(&self) -> bool { self.server.is_some() }

    fn server_outcome_text(&self) -> Option<&str> { self.server_outcome.as_deref() }

    fn collect_events_for(&mut self, wait: Duration) -> TestResult {
        self.collect_matching(wait, &|_| false).map(|_matched| ())
    }

    /// Drain dispatch events until `done` accepts the history or `wait` elapses.
    ///
    /// A predicate lets a positive assertion finish as soon as the event it
    /// waits for has arrived, instead of always paying for the whole window.
    /// Absence assertions pass a predicate that never matches, which keeps the
    /// full window they need to conclude that nothing arrived.
    fn collect_matching(
        &mut self,
        wait: Duration,
        done: &dyn Fn(&[DispatchEvent]) -> bool,
    ) -> TestResult<bool> {
        let deadline = tokio::time::Instant::now() + wait;
        let mut events = self.events.take().ok_or("event receiver not initialized")?;
        while !done(&self.observed) {
            let Some(remaining) = remaining_until(deadline) else {
                break;
            };
            match self.block_on(async { timeout(remaining, events.recv()).await }) {
                Ok(Ok(Some(event))) => self.observed.push(event),
                // Either the sender closed or the window elapsed, so no
                // further event can arrive within it.
                Ok(Ok(None) | Err(_)) => break,
                Err(error) => {
                    self.events = Some(events);
                    return Err(error);
                }
            }
        }
        let matched = done(&self.observed);
        self.events = Some(events);
        Ok(matched)
    }
}

/// Build the fixture application with both routes and optional fragmentation.
fn build_app(
    buffered: Handler<Envelope>,
    streaming: StreamingHandler,
    timeout_ms: Option<u64>,
) -> TestResult<WireframeApp> {
    let configured: WireframeApp = WireframeApp::new()?
        .buffer_capacity(BUFFER_CAPACITY)
        .read_timeout_ms(READ_TIMEOUT_MS)
        .with_message_assembler(test_helpers::TestAssembler);
    let app = match fragmentation_for(timeout_ms)? {
        Some(config) => configured.fragmentation(Some(config)),
        None => configured,
    };
    Ok(app
        .route(BUFFERED_ROUTE, buffered)?
        .streaming_route(STREAM_ROUTE, streaming)?)
}

/// Build the fragmentation config for a scenario that sets an assembly timeout.
fn fragmentation_for(timeout_ms: Option<u64>) -> TestResult<Option<FragmentationConfig>> {
    let Some(millis) = timeout_ms else {
        return Ok(None);
    };
    let message_limit =
        NonZeroUsize::new(BUFFER_CAPACITY.saturating_mul(16)).unwrap_or(NonZeroUsize::MIN);
    let config = FragmentationConfig::for_frame_budget(
        BUFFER_CAPACITY,
        message_limit,
        Duration::from_millis(millis),
    )
    .ok_or("frame budget too small for fragmentation config")?;
    Ok(Some(config))
}

/// Return the time left before `deadline`, or `None` once it has passed.
fn remaining_until(deadline: tokio::time::Instant) -> Option<Duration> {
    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    (!remaining.is_zero()).then_some(remaining)
}

/// Construct the streaming dispatch world used by these scenarios.
///
/// # Errors
///
/// Returns an error if the scenario runtime is unavailable.
#[rustfmt::skip]
#[fixture]
pub fn streaming_dispatch_world() -> TestResult<StreamingDispatchWorld> {
    let world = StreamingDispatchWorld::default();
    world.runtime()?;
    Ok(world)
}

impl Drop for StreamingDispatchWorld {
    fn drop(&mut self) {
        super::server_guard::abort_connection(self.runtime.as_ref(), self.server.take());
    }
}
