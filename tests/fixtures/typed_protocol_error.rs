//! `TypedProtocolErrorWorld` fixture for typed protocol error BDD tests.
//!
//! The world starts a real paired server whose protocol declares a non-unit
//! `ProtocolError`. Its routes stream one frame and then fail, so each
//! scenario observes what the protocol's `handle_error` hook received once
//! the client has seen the stream break.

use std::{
    pin::Pin,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use bytes::Bytes;
use futures::StreamExt;
use rstest::fixture;
use tokio::time::timeout;
use wireframe::{
    WireframeError,
    app::{Envelope, ResponseHandler, WireframeApp},
    client::ClientError,
    hooks::{ConnectionContext, WireframeProtocol},
    response::{FrameStream, Response},
    serializer::BincodeSerializer,
};
use wireframe_testing::{
    TestError,
    TestResult,
    client_pair::{WireframePair, spawn_wireframe_pair},
};

use crate::fixtures::client_streaming::{MessageId, Payload, StreamTestEnvelope};

/// Route whose reply fails with the protocol's declared error type.
pub const DECLARED_ERROR_ROUTE: u32 = 30;
/// Route whose reply fails with a type the protocol does not declare.
pub const UNDECLARED_ERROR_ROUTE: u32 = 31;
/// Maximum frame length shared by the paired client and server.
const MAX_FRAME_LENGTH: usize = 2048;
/// The typed error the declared-error route raises.
const DECLARED_ERROR: QuotaExceeded = QuotaExceeded { limit: 3 };

/// Typed error declared by the protocol under test.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuotaExceeded {
    /// Number of rows the quota allowed.
    limit: u32,
}

/// Upper bound on the whole reply, from its first frame to the disconnect.
const REPLY_TIMEOUT: Duration = Duration::from_secs(20);

/// What the protocol's hooks observed for the failed reply.
#[derive(Debug, Default)]
struct HookRecord {
    /// Errors `handle_error` received, in order.
    errors: Vec<QuotaExceeded>,
    /// Number of times `on_command_end` ran.
    completed_commands: usize,
}

/// Hook observations shared between the protocol and the world.
type SharedHookRecord = Arc<Mutex<HookRecord>>;

/// Test world for typed protocol error scenarios.
pub struct TypedProtocolErrorWorld {
    runtime: Option<tokio::runtime::Runtime>,
    runtime_error: Option<String>,
    pair: Option<WireframePair>,
    hook_record: SharedHookRecord,
    frames_before_failure: usize,
    stream_error: Option<ClientError>,
}

impl std::fmt::Debug for TypedProtocolErrorWorld {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TypedProtocolErrorWorld")
            .field("frames_before_failure", &self.frames_before_failure)
            .field("stream_error", &self.stream_error)
            .finish_non_exhaustive()
    }
}

/// Fixture for `TypedProtocolErrorWorld`.
///
/// The body stays on its own line because the single-line form makes the
/// `#[fixture]` expansion trip `unused_braces`; `rustfmt` would otherwise
/// collapse it.
#[fixture]
#[rustfmt::skip]
pub fn typed_protocol_error_world() -> TypedProtocolErrorWorld {
    TypedProtocolErrorWorld::new()
}

impl TypedProtocolErrorWorld {
    /// Build a world with a fresh current-thread runtime.
    fn new() -> Self {
        let (runtime, runtime_error) = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => (Some(runtime), None),
            Err(error) => (None, Some(format!("failed to create runtime: {error}"))),
        };
        Self {
            runtime,
            runtime_error,
            pair: None,
            hook_record: SharedHookRecord::default(),
            frames_before_failure: 0,
            stream_error: None,
        }
    }

    /// Run a future on the shared runtime while yielding world ownership.
    pub fn block_on<T>(
        &mut self,
        f: impl for<'a> FnOnce(&'a mut Self) -> Pin<Box<dyn std::future::Future<Output = T> + 'a>>,
    ) -> TestResult<T> {
        let error = self
            .runtime_error
            .as_deref()
            .unwrap_or("runtime unavailable");
        let runtime = self.runtime.take().ok_or(error)?;
        // Restore the runtime even when the future panics, so world teardown
        // can still await the paired server before the panic resumes.
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| runtime.block_on(f(self))));
        self.runtime = Some(runtime);
        Ok(result.unwrap_or_else(|payload| std::panic::resume_unwind(payload)))
    }

    /// Start the paired server and client.
    pub async fn start_server(&mut self) -> TestResult {
        if let Some(mut previous) = self.pair.take() {
            previous.shutdown().await?;
        }
        let hook_record = Arc::clone(&self.hook_record);
        let pair = spawn_wireframe_pair(
            move || build_app(Arc::clone(&hook_record)),
            |builder| builder.max_frame_length(MAX_FRAME_LENGTH),
        )
        .await?;
        self.pair = Some(pair);
        Ok(())
    }

    /// Request `route` and read its reply until the stream breaks.
    ///
    /// A failed stream writes no terminator and stops the connection, so the
    /// client's stream ends in a disconnect. The protocol error itself is
    /// never sent to the peer. The server reports it to the hook before it
    /// stops, which makes the hook's record complete by the time the
    /// disconnect is observed here.
    pub async fn request_route(&mut self, route: u32) -> TestResult {
        let pair = self.pair.as_mut().ok_or("server not started")?;
        let request = StreamTestEnvelope {
            id: MessageId::new(route),
            correlation_id: None,
            payload: Payload::new(Vec::new()),
        };
        let client = pair.client_mut()?;
        let mut stream = client.call_streaming::<StreamTestEnvelope>(request).await?;
        // One deadline covers the whole reply: a server that never closes the
        // connection, or that keeps sending frames, must fail the scenario
        // rather than hang it.
        let (frames, error) = timeout(REPLY_TIMEOUT, read_until_stream_ends(&mut stream))
            .await
            .map_err(|_| TestError::Msg("the reply stream did not end in time".into()))?;
        self.frames_before_failure = frames;
        self.stream_error = error;
        Ok(())
    }

    /// Stop the paired server and report how the server itself ended.
    ///
    /// This reports a server that failed to drain. It does not report a
    /// connection task that panicked, because the server contains such a
    /// panic; [`Self::verify_command_completed`] covers that case.
    pub async fn shut_down_server(&mut self) -> TestResult {
        let mut pair = self.pair.take().ok_or("server not started")?;
        pair.shutdown().await
    }

    /// Assert how many data frames arrived before the connection closed.
    ///
    /// The stream must end in the client's disconnect error specifically: a
    /// clean end would mean a terminator was written, and any other error
    /// would mean the stream broke for a reason this scenario does not cover.
    pub fn verify_frames_before_failure(&self, expected: usize) -> TestResult {
        match &self.stream_error {
            Some(ClientError::Wireframe(WireframeError::Io(error)))
                if error.kind() == std::io::ErrorKind::UnexpectedEof => {}
            Some(other) => {
                return Err(TestError::Msg(format!(
                    "the reply stream failed with {other:?}, expected a peer disconnect"
                )));
            }
            None => {
                return Err(TestError::Msg(String::from(
                    "the reply stream ended cleanly, but a failed stream owes no terminator",
                )));
            }
        }
        if self.frames_before_failure != expected {
            return Err(TestError::Msg(format!(
                "expected {expected} frames before the disconnect, received {}",
                self.frames_before_failure
            )));
        }
        Ok(())
    }

    /// Assert the error hook received exactly the declared error.
    pub fn verify_hook_received_declared_error(&self) -> TestResult {
        self.verify_hook_received(&[DECLARED_ERROR])
    }

    /// Assert the error hook never ran.
    pub fn verify_hook_received_nothing(&self) -> TestResult { self.verify_hook_received(&[]) }

    /// Assert the failed reply's command ran its completion hook once.
    ///
    /// The completion hook follows the error hook in the same sequence, so it
    /// runs only if the connection reached the end of that sequence. A
    /// connection task that panicked part-way would break the client's stream
    /// in the same way, but would never complete the command.
    pub fn verify_command_completed(&self) -> TestResult {
        let completed = self
            .hook_record
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .completed_commands;
        if completed != 1 {
            return Err(TestError::Msg(format!(
                "on_command_end ran {completed} times, expected exactly once"
            )));
        }
        Ok(())
    }

    /// Compare the hook's record with `expected`.
    fn verify_hook_received(&self, expected: &[QuotaExceeded]) -> TestResult {
        let received = self
            .hook_record
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .errors
            .clone();
        if received != expected {
            return Err(TestError::Msg(format!(
                "handle_error received {received:?}, expected {expected:?}"
            )));
        }
        Ok(())
    }
}

/// Count the frames a reply yields, and return the error that ended it.
///
/// A clean end returns no error, which means the server wrote a terminator.
async fn read_until_stream_ends<S>(stream: &mut S) -> (usize, Option<ClientError>)
where
    S: futures::Stream<Item = Result<StreamTestEnvelope, ClientError>> + Unpin,
{
    let mut frames = 0;
    while let Some(frame) = stream.next().await {
        match frame {
            Ok(_frame) => frames += 1,
            Err(error) => return (frames, Some(error)),
        }
    }
    (frames, None)
}

/// Build the application whose replies fail after one frame.
fn build_app(
    hook_record: SharedHookRecord,
) -> wireframe::Result<WireframeApp<BincodeSerializer, (), StreamTestEnvelope>> {
    Ok(
        WireframeApp::<BincodeSerializer, (), StreamTestEnvelope>::default()
            .route_fallible_response(DECLARED_ERROR_ROUTE, failing_handler(DECLARED_ERROR))?
            .route_fallible_response(UNDECLARED_ERROR_ROUTE, failing_handler("undeclared"))?
            .with_protocol(QuotaProtocol { hook_record }),
    )
}

/// Handler that streams one frame and then fails with `error`.
fn failing_handler<PE>(error: PE) -> ResponseHandler<StreamTestEnvelope, PE>
where
    PE: Copy + Send + Sync + 'static,
{
    Arc::new(move |_request: &StreamTestEnvelope, _| {
        Box::pin(async move {
            let stream: FrameStream<Envelope, PE> = Box::pin(futures::stream::iter(vec![
                Ok(Envelope::new(2, None, vec![1])),
                Err(WireframeError::Protocol(error)),
            ]));
            Response::Stream(stream)
        })
    })
}

/// Protocol that records each typed error and each completed command.
struct QuotaProtocol {
    /// Record shared with the world.
    hook_record: SharedHookRecord,
}

impl QuotaProtocol {
    /// Apply `update` to the shared record.
    fn record(&self, update: impl FnOnce(&mut HookRecord)) {
        update(
            &mut self
                .hook_record
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
    }
}

impl WireframeProtocol for QuotaProtocol {
    type Frame = Bytes;
    type ProtocolError = QuotaExceeded;

    fn handle_error(&self, error: QuotaExceeded, _ctx: &mut ConnectionContext) {
        self.record(|record| record.errors.push(error));
    }

    fn on_command_end(&self, _ctx: &mut ConnectionContext) {
        self.record(|record| record.completed_commands += 1);
    }
}

impl Drop for TypedProtocolErrorWorld {
    /// Stop a server the scenario left running, so no task outlives it.
    fn drop(&mut self) {
        let (Some(runtime), Some(mut pair)) = (self.runtime.take(), self.pair.take()) else {
            return;
        };
        drop(runtime.block_on(pair.shutdown()));
    }
}
