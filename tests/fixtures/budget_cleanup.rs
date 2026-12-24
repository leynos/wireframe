//! Behavioural fixture for budget cleanup and reclamation scenarios (8.3.6).

use std::{fmt, future::Future, num::NonZeroUsize, str::FromStr, time::Duration};

use futures::SinkExt;
use rstest::fixture;
use tokio::{io::DuplexStream, sync::mpsc};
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
    frame_processing_assembler::FrameProcessingAssembler,
};

const ROUTE_ID: u32 = 92;
const CORRELATION_ID: Option<u64> = Some(21);
const BUFFER_CAPACITY: usize = 512;
const SPIN_ATTEMPTS: usize = 64;
const SERVER_JOIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Parsed as
/// "`timeout_ms` / `per_message` / `per_connection` / `in_flight`".
#[derive(Clone, Copy, Debug)]
pub struct CleanupConfig {
    pub timeout_ms: u64,
    pub per_message: usize,
    pub per_connection: usize,
    pub in_flight: usize,
}

impl FromStr for CleanupConfig {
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

/// Runtime-backed fixture that drives inbound assembly with memory budgets
/// and validates cleanup and budget reclamation semantics.
pub struct BudgetCleanupWorld {
    runtime: Option<tokio::runtime::Runtime>,
    runtime_error: Option<String>,
    client: Option<Framed<DuplexStream, LengthDelimitedCodec>>,
    server: Option<super::server_guard::ConnectionGuard>,
    observed_rx: Option<mpsc::UnboundedReceiver<Vec<u8>>>,
    processed_rx: Option<mpsc::UnboundedReceiver<()>>,
    observed_payloads: Vec<Vec<u8>>,
    last_send_error: Option<String>,
    connection_error: Option<String>,
}

impl BudgetCleanupWorld {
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

impl Default for BudgetCleanupWorld {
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

impl fmt::Debug for BudgetCleanupWorld {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BudgetCleanupWorld")
            .field("client_initialized", &self.client.is_some())
            .field("server_initialized", &self.server.is_some())
            .field("observed_payloads", &self.observed_payloads.len())
            .field("last_send_error", &self.last_send_error)
            .field("connection_error", &self.connection_error)
            .finish_non_exhaustive()
    }
}

/// Construct the default world used by budget cleanup BDD tests.
///
/// # Errors
///
/// Returns an error if the scenario runtime is unavailable.
#[rustfmt::skip]
#[fixture]
pub fn budget_cleanup_world() -> TestResult<BudgetCleanupWorld> {
    let world = BudgetCleanupWorld::default();
    world.runtime()?;
    Ok(world)
}

impl BudgetCleanupWorld {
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
            return Err("nested Tokio runtime detected in cleanup fixture".into());
        }
        Ok(self.runtime()?.block_on(future))
    }

    /// Start the app under test using the supplied budget and timeout config.
    #[expect(
        deprecated,
        reason = "fixture covers the legacy builder connection API"
    )]
    pub fn start_app(&mut self, config: CleanupConfig) -> TestResult {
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

        let mut previous = self.server.take();
        let reaped = self.block_on(super::server_guard::reap_connection(&mut previous));
        self.server = previous;
        reaped??;
        self.block_on(async { tokio::time::pause() })?;
        let server = super::server_guard::guard_connection(
            self.runtime()?
                .spawn(async move { app.handle_connection_result(server_stream).await }),
        );

        self.client = Some(client);
        self.server = Some(server);
        self.observed_rx = Some(rx);
        self.processed_rx = Some(processed_rx);
        self.observed_payloads.clear();
        self.last_send_error = None;
        self.connection_error = None;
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

    /// Let the wall clock pass the assembly timeout duration.
    pub fn wait_millis(&mut self, millis: u64) -> TestResult {
        // Assembly expiry uses `std::time::Instant`; Tokio time alone would
        // leave the stored assembly deadline unchanged.
        std::thread::sleep(Duration::from_millis(millis));
        self.spin_runtime()
    }

    /// Wait until the server has parsed one previously written frame header.
    pub fn wait_for_frame_processed(&mut self) -> TestResult {
        let mut processed_rx = self
            .processed_rx
            .take()
            .ok_or("frame-processing receiver not initialized")?;
        let result = self.block_on(async {
            tokio::time::timeout(Duration::from_secs(1), processed_rx.recv()).await
        });
        self.processed_rx = Some(processed_rx);
        match result? {
            Ok(Some(())) => self.spin_runtime(),
            Ok(None) => Err("frame-processing signal channel closed".into()),
            Err(_) => Err("server did not process a frame within one second".into()),
        }
    }

    /// Drop the client half of the duplex stream, triggering EOF on the
    /// server side. This exercises the RAII cleanup path where
    /// `MessageAssemblyState` (and all partial assemblies) is freed by the
    /// normal scope-based drop in `process_stream`.
    pub fn disconnect_client(&mut self) { self.client.take(); }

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

    /// Assert that no connection error has occurred.
    ///
    /// Drops the client (if still held) so the server sees EOF and can
    /// finish cleanly, then joins the server task with a bounded timeout.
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

    /// Serialize and send a payload, then give runtime tasks a bounded
    /// cooperative yield; serialization, send, and runtime errors propagate.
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

        self.record_send_result(send_result)?;
        self.spin_runtime()
    }

    /// Yield cooperatively to runtime tasks for a bounded number of turns.
    /// This gives ready work a chance to progress but does not guarantee
    /// completion.
    ///
    /// # Errors
    ///
    /// Returns an error if unavailable or called within a Tokio runtime.
    fn spin_runtime(&self) -> TestResult {
        self.block_on(async {
            for _ in 0..8 {
                tokio::task::yield_now().await;
            }
        })?;
        Ok(())
    }

    fn record_send_result(&mut self, send_result: TestResult<std::io::Result<()>>) -> TestResult {
        let result = send_result.and_then(|io_result| io_result.map_err(Into::into));
        if let Err(ref error) = result {
            self.last_send_error = Some(error.to_string());
        } else {
            self.last_send_error = None;
        }
        result
    }

    /// Join the server task with a bounded timeout to prevent indefinite
    /// hangs.
    fn join_server(&mut self) -> TestResult<std::io::Result<()>> {
        let server = self.server.take().ok_or("server not initialized")?;
        self.block_on(super::server_guard::join_connection(
            server,
            SERVER_JOIN_TIMEOUT,
        ))?
    }

    /// Move currently queued payloads into the observed list without waiting.
    ///
    /// # Errors
    ///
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

#[cfg(test)]
#[path = "budget_cleanup_tests.rs"]
mod tests;

impl Drop for BudgetCleanupWorld {
    fn drop(&mut self) {
        super::server_guard::abort_connection(self.runtime.as_ref(), self.server.take());
    }
}
