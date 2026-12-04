//! Behavioural fixture for budget pressure and dimension interactions (8.3.6).

use std::{fmt, future::Future, num::NonZeroUsize, str::FromStr, time::Duration};

use futures::SinkExt;
use rstest::fixture;
use tokio::{io::DuplexStream, sync::mpsc, task::JoinHandle};
use tokio_util::codec::{Framed, LengthDelimitedCodec};
use wireframe::{
    app::{BudgetBytes, Envelope, Handler, MemoryBudgets, WireframeApp},
    fragment::FragmentationConfig,
    message_assembler::{FrameSequence, MessageKey},
    serializer::{BincodeSerializer, Serializer},
    test_helpers,
};
pub use wireframe_testing::TestResult;

use super::{
    budget_config_parser::parse_standard_budget_config,
    frame_processing_assembler::{FrameProcessingAssembler, FrameSignal, poll_frame_signal},
    virtual_time::advance_duration,
};

const ROUTE_ID: u32 = 93;
const CORRELATION_ID: Option<u64> = Some(22);
const BUFFER_CAPACITY: usize = 512;
const SPIN_ATTEMPTS: usize = 64;
const SERVER_JOIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Parsed as "`timeout_ms` / `per_message` / `per_connection` / `in_flight`".
#[derive(Clone, Copy, Debug)]
pub struct TransitionConfig {
    pub timeout_ms: u64,
    pub per_message: usize,
    pub per_connection: usize,
    pub in_flight: usize,
}

impl FromStr for TransitionConfig {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let parsed = parse_standard_budget_config(s)?;
        Ok(Self {
            timeout_ms: parsed.timeout_ms,
            per_message: parsed.per_message,
            per_connection: parsed.per_connection,
            in_flight: parsed.in_flight,
        })
    }
}

/// Drives inbound assembly and validates budget pressure and dimension interactions.
pub struct BudgetTransitionsWorld {
    runtime: Option<tokio::runtime::Runtime>,
    runtime_error: Option<String>,
    client: Option<Framed<DuplexStream, LengthDelimitedCodec>>,
    server: Option<JoinHandle<std::io::Result<()>>>,
    observed_rx: Option<mpsc::UnboundedReceiver<Vec<u8>>>,
    processed_rx: Option<mpsc::UnboundedReceiver<()>>,
    observed_payloads: Vec<Vec<u8>>,
    last_send_error: Option<String>,
    connection_error: Option<String>,
}

impl BudgetTransitionsWorld {
    fn with_runtime(
        runtime: Option<tokio::runtime::Runtime>,
        runtime_error: Option<String>,
    ) -> Self {
        Self {
            runtime,
            runtime_error,
            client: None,
            server: None,
            observed_rx: None,
            processed_rx: None,
            observed_payloads: Vec::new(),
            last_send_error: None,
            connection_error: None,
        }
    }
}

impl Default for BudgetTransitionsWorld {
    fn default() -> Self {
        match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => Self::with_runtime(Some(runtime), None),
            Err(error) => {
                Self::with_runtime(None, Some(format!("failed to create runtime: {error}")))
            }
        }
    }
}

impl fmt::Debug for BudgetTransitionsWorld {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BudgetTransitionsWorld")
            .field("client_initialized", &self.client.is_some())
            .field("server_initialized", &self.server.is_some())
            .field("observed_payloads", &self.observed_payloads.len())
            .field("last_send_error", &self.last_send_error)
            .field("connection_error", &self.connection_error)
            .finish_non_exhaustive()
    }
}

/// Construct the default world used by budget transitions BDD tests.
///
/// # Errors
///
/// Returns an error if the scenario runtime is unavailable.
#[rustfmt::skip]
#[fixture]
pub fn budget_transitions_world() -> TestResult<BudgetTransitionsWorld> {
    let world = BudgetTransitionsWorld::default();
    world.runtime()?;
    Ok(world)
}

impl BudgetTransitionsWorld {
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
            return Err("nested Tokio runtime detected in transitions fixture".into());
        }
        Ok(self.runtime()?.block_on(future))
    }

    /// Start the app under test using the supplied budget and timeout config.
    #[expect(
        deprecated,
        reason = "fixture covers the legacy builder connection API"
    )]
    pub fn start_app(&mut self, config: TransitionConfig) -> TestResult {
        let Some(fragment_limit) = NonZeroUsize::new(BUFFER_CAPACITY.saturating_mul(16)) else {
            return Err("buffer-derived fragment limit should be non-zero".into());
        };
        let fragmentation = FragmentationConfig::for_frame_budget(
            BUFFER_CAPACITY,
            fragment_limit,
            Duration::from_millis(config.timeout_ms),
        )
        .ok_or("failed to derive fragmentation config for test fixture")?;

        let per_message =
            NonZeroUsize::new(config.per_message).ok_or("per_message must be non-zero")?;
        let per_connection =
            NonZeroUsize::new(config.per_connection).ok_or("per_connection must be non-zero")?;
        let in_flight = NonZeroUsize::new(config.in_flight).ok_or("in_flight must be non-zero")?;
        let budgets = MemoryBudgets::new(
            BudgetBytes::new(per_message),
            BudgetBytes::new(per_connection),
            BudgetBytes::new(in_flight),
        );

        let (tx, rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (assembler, processed_rx) = FrameProcessingAssembler::new();
        let handler: Handler<Envelope> = std::sync::Arc::new(move |envelope: &Envelope, _| {
            let sender = tx.clone();
            let payload = envelope.payload_bytes().to_vec();
            Box::pin(async move {
                drop(sender.send(payload));
            })
        });

        let app: WireframeApp = WireframeApp::new()?
            .buffer_capacity(BUFFER_CAPACITY)
            .fragmentation(Some(fragmentation))
            .with_message_assembler(assembler)
            .memory_budgets(budgets)
            .route(ROUTE_ID, handler)?;

        let codec = app.length_codec();
        let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
        let client = Framed::new(client_stream, codec);

        self.block_on(async { tokio::time::pause() })?;
        let server = self
            .runtime()?
            .spawn(async move { app.handle_connection_result(server_stream).await });

        self.client = Some(client);
        self.server = Some(server);
        self.observed_rx = Some(rx);
        self.processed_rx = Some(processed_rx);
        self.observed_payloads.clear();
        self.last_send_error = None;
        self.connection_error = None;
        Ok(())
    }

    /// Send multiple non-final first frames for keys in a range.
    ///
    /// Send errors are intentionally ignored: the scenarios that call this
    /// method overflow the budget, so the server aborts mid-way; the caller
    /// asserts the abort reason via [`Self::assert_connection_aborted`].
    pub fn send_first_frames_for_range(&mut self, start: u64, end: u64, body: &str) -> TestResult {
        for key in start..=end {
            if self.send_first_frame(key, body).is_err() {
                break;
            }
            self.spin_runtime()?;
        }
        Ok(())
    }

    /// Send a non-final first frame for the provided message key.
    pub fn send_first_frame(&mut self, key: u64, body: &str) -> TestResult {
        let payload =
            test_helpers::first_frame_payload(MessageKey::from(key), body.as_bytes(), false, None)?;
        self.send_payload(payload)
    }

    /// Send a final continuation frame for the provided message key.
    pub fn send_final_continuation_frame(
        &mut self,
        key: u64,
        sequence: u32,
        body: &str,
    ) -> TestResult {
        let payload = test_helpers::continuation_frame_payload(
            MessageKey::from(key),
            FrameSequence::from(sequence),
            body.as_bytes(),
            true,
        )?;
        self.send_payload(payload)
    }

    /// Wait until the server has parsed one previously written frame header.
    pub fn wait_for_frame_processed(&mut self) -> TestResult {
        let mut processed_rx = self
            .processed_rx
            .take()
            .ok_or("frame-processing receiver not initialized")?;
        let signal = poll_frame_signal(self.runtime()?, &mut processed_rx);
        self.processed_rx = Some(processed_rx);
        match signal {
            FrameSignal::Processed => self.spin_runtime(),
            FrameSignal::ChannelClosed => Err("frame-processing signal channel closed".into()),
            FrameSignal::Pending => {
                Err("server did not process a frame within the bounded wait".into())
            }
        }
    }

    /// Advance Tokio virtual time by `millis` plus one timer-wheel tick.
    pub fn advance_millis(&mut self, millis: u64) -> TestResult {
        self.block_on(async { tokio::time::advance(advance_duration(millis)).await })?;
        self.spin_runtime()
    }

    /// Assert that budget enforcement terminated the connection with `InvalidData`.
    pub fn assert_connection_aborted(&mut self) -> TestResult {
        self.spin_runtime()?;
        self.drain_ready_payloads()?;
        match self.join_server()? {
            Ok(()) => Err("expected connection to abort, but it completed successfully".into()),
            Err(error) => self.record_abort_error(&error),
        }
    }

    /// Accept an `InvalidData` abort and remember its text; reject any other kind.
    fn record_abort_error(&mut self, error: &std::io::Error) -> TestResult {
        let kind = error.kind();
        if kind == std::io::ErrorKind::InvalidData {
            self.connection_error = Some(error.to_string());
            return Ok(());
        }
        Err(format!("expected budget-related InvalidData error, got {kind:?}: {error}").into())
    }

    /// Assert that the expected payload is eventually observed.
    pub fn assert_payload_received(&mut self, expected: &str) -> TestResult {
        let expected_bytes = expected.as_bytes();
        for _ in 0..SPIN_ATTEMPTS {
            self.drain_ready_payloads()?;
            if self
                .observed_payloads
                .iter()
                .any(|payload| payload.as_slice() == expected_bytes)
            {
                return Ok(());
            }
            self.block_on(async { tokio::task::yield_now().await })?;
        }

        Err(format!(
            "expected payload {:?} not observed; observed={:?}",
            expected_bytes, self.observed_payloads
        )
        .into())
    }

    /// Drive ready runtime work and record the payloads available without waiting.
    pub fn collect_ready_payloads(&mut self) -> TestResult {
        self.spin_runtime()?;
        self.drain_ready_payloads()
    }

    /// Assert that the recorded observation contains no completed payload.
    pub fn assert_no_payload_ready(&self) -> TestResult {
        if self.observed_payloads.is_empty() {
            return Ok(());
        }
        Err(format!(
            "expected no payload to be ready, observed={:?}",
            self.observed_payloads
        )
        .into())
    }

    /// Assert that no connection error has occurred.
    pub fn assert_no_connection_error(&mut self) -> TestResult {
        if let Some(ref error) = self.connection_error {
            return Err(format!("unexpected connection error: {error}").into());
        }
        // Drop the client so the server sees EOF and can finish cleanly.
        self.client.take();
        match self.join_server()? {
            Ok(()) => Ok(()),
            Err(error) => Err(format!("server task returned error: {error}").into()),
        }
    }

    /// Send a payload, yield cooperatively, and propagate errors.
    fn send_payload(&mut self, payload: Vec<u8>) -> TestResult {
        let envelope = Envelope::new(ROUTE_ID, CORRELATION_ID, payload);
        let serializer = BincodeSerializer;
        let frame = serializer.serialize(&envelope)?;

        let mut client = self.client.take().ok_or("client not initialized")?;
        let send_result = self.block_on(async {
            client.send(bytes::Bytes::from(frame)).await?;
            SinkExt::<bytes::Bytes>::flush(&mut client).await?;
            Ok::<(), std::io::Error>(())
        });
        self.client = Some(client);

        let result = send_result.and_then(|io_result| io_result.map_err(Into::into));
        if let Err(ref error) = result {
            self.last_send_error = Some(error.to_string());
        } else {
            self.last_send_error = None;
        }
        result?;
        self.spin_runtime()
    }

    /// Join the server task with a bounded timeout.
    fn join_server(&mut self) -> TestResult<std::io::Result<()>> {
        let server = self.server.take().ok_or("server not initialized")?;
        let join_result =
            self.block_on(async { tokio::time::timeout(SERVER_JOIN_TIMEOUT, server).await })?;
        match join_result {
            Ok(Ok(io_result)) => Ok(io_result),
            Ok(Err(join_error)) => Err(format!("server task panicked: {join_error}").into()),
            Err(_elapsed) => Err("server task did not complete within timeout".into()),
        }
    }

    /// Yield cooperatively to runtime tasks for a bounded number of turns.
    /// Ready work can progress, but completion is not guaranteed; an
    /// unavailable or nested runtime produces an error.
    fn spin_runtime(&self) -> TestResult {
        self.block_on(async {
            for _ in 0..8 {
                tokio::task::yield_now().await;
            }
        })?;
        Ok(())
    }

    /// Move currently queued payloads into the observed list without waiting.
    /// Returns an error if the payload receiver is not initialized.
    fn drain_ready_payloads(&mut self) -> TestResult {
        let mut observed_rx = self.observed_rx.take().ok_or("receiver not initialized")?;
        while let Ok(payload) = observed_rx.try_recv() {
            self.observed_payloads.push(payload);
        }
        self.observed_rx = Some(observed_rx);
        Ok(())
    }
}
