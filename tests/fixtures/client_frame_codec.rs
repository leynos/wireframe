//! `ClientFrameCodecWorld` fixture for client codec-selection BDD tests.
//!
//! The world pairs a `WireframeClient` built with the `MySQL` example codec
//! against either a `WireframeApp` using the same codec or a raw peer that
//! decodes `MySQL` frames, so scenarios can observe both the round trip and
//! the frames that reach the wire.

use std::{
    io,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use futures::StreamExt;
use rstest::fixture;
use tokio::net::TcpListener;
use tokio_util::codec::FramedRead;
use wireframe::{
    client::{ClientError, ClientWireframeError, SendStreamingConfig, WireframeClient},
    codec::{FrameCodec, examples::MysqlFrameCodec},
    rewind_stream::RewindStream,
    serializer::BincodeSerializer,
    server::WireframeServer,
    test_helpers::ServerTaskGuard,
};
pub use wireframe_testing::TestResult;
use wireframe_testing::{
    CommonTestApp,
    CommonTestEnvelope,
    RunningWireframeServer,
    echo_handler,
    spawn_wireframe_server,
};

/// Frame limit of the echo server and of the recording peer's decoder; large
/// enough that only the client's own limit constrains a scenario.
const PEER_FRAME_LIMIT: usize = 1024;

/// Client under test: the default serializer over TCP with `MySQL` framing.
type MysqlClient =
    WireframeClient<BincodeSerializer, RewindStream<tokio::net::TcpStream>, (), MysqlFrameCodec>;

/// Test world for client codec-selection scenarios.
pub struct ClientFrameCodecWorld {
    runtime: tokio::runtime::Runtime,
    addr: Option<SocketAddr>,
    server: Option<RunningWireframeServer>,
    handled: Arc<AtomicUsize>,
    recorder: Option<ServerTaskGuard<io::Result<Vec<Vec<u8>>>>>,
    client: Option<MysqlClient>,
    reply: Option<CommonTestEnvelope>,
    request: Option<CommonTestEnvelope>,
    protocol_header: Vec<u8>,
    recorded_payloads: Vec<Vec<u8>>,
    last_error: Option<ClientError>,
}

impl std::fmt::Debug for ClientFrameCodecWorld {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientFrameCodecWorld")
            .field("addr", &self.addr)
            .field("handled", &self.handled.load(Ordering::SeqCst))
            .field("recorded_payloads", &self.recorded_payloads.len())
            .finish_non_exhaustive()
    }
}

impl Drop for ClientFrameCodecWorld {
    /// Stop and await a recording peer that a failed scenario left running.
    ///
    /// `Drop` cannot report the peer's outcome, so the abort-and-join result is
    /// discarded; awaiting still guarantees the task does not outlive the
    /// world. The world's own runtime is used because it owns the task.
    fn drop(&mut self) {
        self.client.take();
        if let Some(guard) = self.recorder.take() {
            let _cleanup = self.runtime.block_on(guard.abort_and_join());
        }
        if let Some(mut server) = self.server.take() {
            let _cleanup = self.runtime.block_on(server.shutdown());
        }
    }
}

/// Fixture for `ClientFrameCodecWorld`.
///
/// # Errors
///
/// Returns an error if Tokio runtime initialization fails.
#[rustfmt::skip]
#[fixture]
pub fn client_frame_codec_world() -> TestResult<ClientFrameCodecWorld> {
    ClientFrameCodecWorld::new()
}

/// Body of `len` bytes whose content identifies each position.
fn test_body(len: usize) -> Vec<u8> { (0..=u8::MAX).cycle().take(len).collect() }

impl ClientFrameCodecWorld {
    fn new() -> TestResult<Self> {
        let runtime = tokio::runtime::Runtime::new()
            .map_err(|error| format!("client frame codec fixture setup failed: {error}"))?;
        Ok(Self {
            runtime,
            addr: None,
            server: None,
            handled: Arc::new(AtomicUsize::new(0)),
            recorder: None,
            client: None,
            reply: None,
            request: None,
            protocol_header: Vec::new(),
            recorded_payloads: Vec::new(),
            last_error: None,
        })
    }

    /// Start a single-route echo app framing with the `MySQL` codec.
    ///
    /// # Errors
    ///
    /// Returns an error if the server fails to start.
    pub fn start_echo_server(&mut self) -> TestResult {
        self.reap_previous()?;
        let handler = echo_handler(&self.handled);
        let factory = move || -> TestResult<_> {
            Ok(CommonTestApp::new()?
                .with_codec(MysqlFrameCodec::new(PEER_FRAME_LIMIT))
                .route(1, handler.clone())?)
        };
        let server = self.runtime.block_on(spawn_wireframe_server(
            WireframeServer::new(factory).workers(1),
        ))?;
        self.addr = Some(server.local_addr());
        self.server = Some(server);
        Ok(())
    }

    /// Start a peer that decodes `MySQL` frames until the client disconnects.
    ///
    /// # Errors
    ///
    /// Returns an error if the listener cannot be bound.
    pub fn start_recording_peer(&mut self) -> TestResult {
        self.reap_previous()?;
        let listener = self.runtime.block_on(TcpListener::bind("127.0.0.1:0"))?;
        self.addr = Some(listener.local_addr()?);
        self.recorder = Some(ServerTaskGuard::new(self.runtime.spawn(async move {
            let (stream, _) = listener.accept().await?;
            let decoder = MysqlFrameCodec::new(PEER_FRAME_LIMIT).decoder();
            let mut frames = FramedRead::new(stream, decoder);
            let mut payloads = Vec::new();
            while let Some(frame) = frames.next().await {
                payloads.push(MysqlFrameCodec::frame_payload(&frame?).to_vec());
            }
            Ok(payloads)
        })));
        Ok(())
    }

    /// Stop and await any server or recording peer a previous scenario left.
    fn reap_previous(&mut self) -> TestResult {
        if let Some(mut server) = self.server.take() {
            self.runtime.block_on(server.shutdown())?;
        }
        let Some(guard) = self.recorder.take() else {
            return Ok(());
        };
        match self.runtime.block_on(guard.abort_and_join()) {
            Ok(Some(Err(error))) => Err(format!("recording peer failed: {error}").into()),
            Ok(_) => Ok(()),
            Err(error) => Err(format!("recording peer panicked: {error}").into()),
        }
    }

    /// Connect a client framing with a `MySQL` codec of the given limit.
    ///
    /// # Errors
    ///
    /// Returns an error if no peer is running or the connection fails.
    pub fn connect_client(&mut self, max_frame_length: usize) -> TestResult {
        let addr = self.addr.ok_or("no peer is running")?;
        let client = self.runtime.block_on(
            WireframeClient::builder()
                .with_codec(MysqlFrameCodec::new(max_frame_length))
                .connect(addr),
        )?;
        self.client = Some(client);
        Ok(())
    }

    /// Send one request and store the reply.
    ///
    /// # Errors
    ///
    /// Returns an error if the client is not connected or the call fails.
    pub fn call(&mut self, correlation_id: u64) -> TestResult {
        let client = self.client.as_mut().ok_or("client not connected")?;
        let request = CommonTestEnvelope::new(1, Some(correlation_id), b"shared framing".to_vec());
        let reply: CommonTestEnvelope = self.runtime.block_on(client.call(&request))?;
        self.request = Some(request);
        self.reply = Some(reply);
        Ok(())
    }

    /// Stream a generated body, then disconnect and collect what the peer
    /// recorded.
    ///
    /// A rejected send is stored for the scenario to inspect instead of being
    /// returned, because the unhappy path asserts on it.
    ///
    /// # Errors
    ///
    /// Returns an error if the client is not connected or the peer fails.
    pub fn stream_body(&mut self, body_len: usize, header_len: usize) -> TestResult {
        let mut client = self.client.take().ok_or("client not connected")?;
        self.protocol_header = vec![0xa5; header_len];
        let body = test_body(body_len);
        let outcome = self.runtime.block_on(async {
            let result = client
                .send_streaming(
                    &self.protocol_header,
                    body.as_slice(),
                    SendStreamingConfig::default(),
                )
                .await;
            client.close().await;
            result
        });
        self.last_error = outcome.err();

        let recorder = self.recorder.take().ok_or("no recording peer")?;
        self.recorded_payloads = self
            .runtime
            .block_on(recorder.join())
            .map_err(|error| format!("recording peer panicked: {error}"))??;
        Ok(())
    }

    /// Assert the reply echoes the request under the expected correlation.
    ///
    /// # Errors
    ///
    /// Returns an error if the reply is missing or differs from the request.
    pub fn assert_echoed_reply(&self, correlation_id: u64) -> TestResult {
        let reply = self.reply.as_ref().ok_or("no reply stored")?;
        if reply.correlation_id != Some(correlation_id) {
            return Err(format!(
                "expected correlation id {correlation_id}, got {:?}",
                reply.correlation_id
            )
            .into());
        }
        if Some(reply) != self.request.as_ref() {
            return Err(format!("reply {reply:?} does not echo the request").into());
        }
        Ok(())
    }

    /// Assert how many requests the echo route handled.
    ///
    /// # Errors
    ///
    /// Returns an error if the count differs.
    pub fn assert_handled(&self, expected: usize) -> TestResult {
        let handled = self.handled.load(Ordering::SeqCst);
        if handled != expected {
            return Err(format!("server handled {handled} requests, expected {expected}").into());
        }
        Ok(())
    }

    /// Assert that every recorded payload fits the given limit.
    ///
    /// # Errors
    ///
    /// Returns an error if no payload was recorded or one exceeds the limit.
    pub fn assert_payloads_within(&self, limit: usize) -> TestResult {
        let largest = self
            .recorded_payloads
            .iter()
            .map(Vec::len)
            .max()
            .ok_or("no payload was recorded")?;
        if largest > limit {
            return Err(format!("a {largest}-byte payload exceeds the {limit}-byte limit").into());
        }
        Ok(())
    }

    /// Assert that the recorded payloads carry the generated body.
    ///
    /// # Errors
    ///
    /// Returns an error if a payload lacks the header or the body differs.
    pub fn assert_body_received(&self, body_len: usize) -> TestResult {
        let mut received = Vec::new();
        for payload in &self.recorded_payloads {
            let chunk = payload
                .strip_prefix(self.protocol_header.as_slice())
                .ok_or("a recorded payload does not start with the protocol header")?;
            received.extend_from_slice(chunk);
        }
        if received != test_body(body_len) {
            return Err(format!(
                "received {} body bytes that do not match the {body_len}-byte body",
                received.len()
            )
            .into());
        }
        Ok(())
    }

    /// Assert that the streaming send was rejected as an invalid request.
    ///
    /// # Errors
    ///
    /// Returns an error if the send succeeded or failed for another reason.
    pub fn assert_invalid_request(&self) -> TestResult {
        match &self.last_error {
            Some(ClientError::Wireframe(ClientWireframeError::Io(error)))
                if error.kind() == io::ErrorKind::InvalidInput =>
            {
                Ok(())
            }
            other => Err(format!("expected an InvalidInput I/O error, got {other:?}").into()),
        }
    }

    /// Assert that the peer recorded nothing.
    ///
    /// # Errors
    ///
    /// Returns an error if any payload reached the peer.
    pub fn assert_nothing_recorded(&self) -> TestResult {
        if self.recorded_payloads.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "expected no payloads, the peer recorded {}",
                self.recorded_payloads.len()
            )
            .into())
        }
    }

    /// Close the client and stop the echo server.
    ///
    /// # Errors
    ///
    /// Returns an error if the server does not shut down cleanly.
    pub fn shutdown(&mut self) -> TestResult {
        if let Some(client) = self.client.take() {
            self.runtime.block_on(client.close());
        }
        if let Some(mut server) = self.server.take() {
            self.runtime.block_on(server.shutdown())?;
        }
        Ok(())
    }
}
