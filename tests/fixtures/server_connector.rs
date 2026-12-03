//! BDD world for caller-supplied connector scenarios.
//!
//! The world owns the server, the connector's observations, and the runtime.

use std::{
    io,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use bytes::BytesMut;
use futures::FutureExt;
use googletest::prelude::{contains_substring, eq, verify_that};
use rstest::fixture;
use tokio::{net::TcpStream, time::timeout};
use wireframe::{
    app::{Envelope, Handler, WireframeApp},
    client::{WireframeClient, WireframeClientBuilder},
    message::Message,
    preamble::{read_preamble, write_preamble},
    rewind_stream::RewindStream,
    serializer::BincodeSerializer,
    server::{Unbound, WireframeServer},
};
pub use wireframe_testing::TestResult;
use wireframe_testing::{
    Echo,
    RunningWireframeServer,
    TestError,
    spawn_wireframe_server_and_connect,
    wait_for_listener_release,
};

#[path = "../common/tagging_codec.rs"]
mod tagging_codec;

use tagging_codec::{TaggingCodec, WRAP_TAG};

use super::client_preamble::TestPreamble;

/// Route served by the connector scenarios' application.
const ROUTE: u32 = 7;
/// Version the server accepts in the login handshake.
pub const ACCEPTED_VERSION: u16 = 7;
/// Version the rejecting scenario's client offers.
pub const REJECTED_VERSION: u16 = 99;
/// Payload echoed by the routed request.
const PAYLOAD: u8 = 42;
/// Correlation identifier used by the routed request.
const CORRELATION: u64 = 11;
/// Upper bound for one handshake or exchange step.
const STEP_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum frame length shared by the server codec and the client.
const MAX_FRAME_LENGTH: usize = 2048;
/// Diagnostic the rejecting connector reports.
pub const HANDSHAKE_REJECTED: &str = "connector rejected the server handshake";

/// Application type served by the connector scenarios.
type ConnectorApp = WireframeApp<BincodeSerializer, (), Envelope, TaggingCodec>;
/// Configured but unbound server the connector step starts.
type ServerUnderTest = WireframeServer<
    fn() -> TestResult<ConnectorApp>,
    TestPreamble,
    Unbound,
    BincodeSerializer,
    (),
    Envelope,
    TaggingCodec,
>;

/// Caller-defined protocol client returned by the connector.
struct ProtocolClient {
    /// Default Wireframe client carrying the framed transport.
    inner: WireframeClient<BincodeSerializer, RewindStream<TcpStream>, ()>,
}

impl ProtocolClient {
    /// Send one routed request and return the decoded reply.
    async fn request(&mut self, request: &Envelope) -> TestResult<Envelope> {
        Ok(self.inner.call(request).await?)
    }

    /// Close the client, running any registered teardown hooks.
    async fn close(self) { self.inner.close().await; }
}

/// Server acknowledgement read by the connector's login handshake.
#[derive(bincode::Encode, bincode::BorrowDecode)]
struct ConnectorAck {
    /// Whether the server accepted the offered protocol version.
    accepted: bool,
}

impl ConnectorAck {
    /// Build an acknowledgement with the given verdict.
    const fn new(accepted: bool) -> Self { Self { accepted } }
}

/// Observations the connector records for the scenario assertions.
#[derive(Default)]
struct Observations {
    /// Version the server's preamble success hook observed.
    version: Option<u16>,
    /// Acknowledgement the client read from the server.
    ack: Option<ConnectorAck>,
    /// Tag the client's receive hook stripped from the reply frame.
    tag: Option<u8>,
    /// Address the connector received before connecting.
    addr: Option<SocketAddr>,
}

/// BDD world for caller-supplied connector scenarios.
pub struct ServerConnectorWorld {
    /// Runtime driving every asynchronous step.
    runtime: tokio::runtime::Runtime,
    /// Configured server waiting for the connector step.
    server: Option<ServerUnderTest>,
    /// Running handle after a successful connection.
    running: Option<RunningWireframeServer>,
    /// Connected protocol client after a successful connection.
    client: Option<ProtocolClient>,
    /// Decoded reply from the routed request.
    reply: Option<Envelope>,
    /// Observations shared with the connector and the server hook.
    observations: Arc<Mutex<Observations>>,
    /// Version the client offers in the login handshake.
    offered_version: u16,
    /// Failure reported by the connector step, when it failed.
    failure: Option<TestError>,
}

/// Fixture for [`ServerConnectorWorld`].
#[rustfmt::skip]
#[fixture]
pub fn server_connector_world() -> TestResult<ServerConnectorWorld> {
    Ok(ServerConnectorWorld {
        runtime: tokio::runtime::Runtime::new().map_err(|error| {
            format!("server connector fixture setup failed: {error}")
        })?,
        server: None,
        running: None,
        client: None,
        reply: None,
        observations: Arc::new(Mutex::new(Observations::default())),
        offered_version: ACCEPTED_VERSION,
        failure: None,
    })
}

impl ServerConnectorWorld {
    /// Configure a server whose login hook accepts `offered_version`.
    pub fn configure_server(&mut self, offered_version: u16) {
        self.offered_version = offered_version;
        let observations = Arc::clone(&self.observations);
        let factory: fn() -> TestResult<ConnectorApp> = build_app;
        let server = WireframeServer::new(factory)
            .workers(1)
            .with_preamble::<TestPreamble>()
            .on_preamble_decode_success(move |preamble: &TestPreamble, stream: &mut TcpStream| {
                let hook_observations = Arc::clone(&observations);
                let version = preamble.version();
                async move {
                    record_version(&hook_observations, version);
                    write_preamble(stream, &ConnectorAck::new(version == ACCEPTED_VERSION))
                        .await
                        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
                    Ok(())
                }
                .boxed()
            });
        self.server = Some(server);
    }

    /// Start the server and run the caller's login connector.
    ///
    /// With `send_request`, one routed request follows the handshake and its
    /// reply is stored.
    ///
    /// # Errors
    ///
    /// Returns an error if the server is not configured or the exchange cannot
    /// be bounded and stored.
    pub fn run_connector(&mut self, send_request: bool) -> TestResult {
        let server = self
            .server
            .take()
            .ok_or_else(|| TestError::Msg("server not configured".to_owned()))?;
        let observations = Arc::clone(&self.observations);
        let version = self.offered_version;
        let payload = Echo(PAYLOAD).to_bytes()?;
        let request = send_request.then(|| Envelope::new(ROUTE, Some(CORRELATION), payload));
        let outcome = self
            .runtime
            .block_on(async {
                timeout(
                    STEP_TIMEOUT,
                    spawn_wireframe_server_and_connect(server, move |addr| async move {
                        login(addr, &observations, version, request).await
                    }),
                )
                .await
            })
            .map_err(|_| TestError::Msg("the connector step exceeded its bound".to_owned()))?;
        match outcome {
            Ok((running, (client, reply))) => {
                self.running = Some(running);
                self.client = Some(client);
                self.reply = reply;
                Ok(())
            }
            Err(error) => {
                self.failure = Some(error);
                Ok(())
            }
        }
    }

    /// Assert the version, acknowledgement, tag, and decoded reply.
    ///
    /// # Errors
    ///
    /// Returns an error when any observed protocol value differs.
    pub fn assert_exchange(&self) -> TestResult {
        let locked = self
            .observations
            .lock()
            .map_err(|_| TestError::Msg("the observations lock was poisoned".to_owned()))?;
        verify_that!(locked.version, eq(Some(ACCEPTED_VERSION)))
            .map_err(|failure| TestError::Msg(format!("negotiated version: {failure}")))?;
        verify_that!(accepted(&locked), eq(true))
            .map_err(|failure| TestError::Msg(format!("server acknowledgement: {failure}")))?;
        verify_that!(locked.tag, eq(Some(WRAP_TAG)))
            .map_err(|failure| TestError::Msg(format!("reply tag: {failure}")))?;
        let reply = self
            .reply
            .as_ref()
            .ok_or_else(|| TestError::Msg("no reply was stored".to_owned()))?;
        let expected = Envelope::new(ROUTE, Some(CORRELATION), Echo(PAYLOAD).to_bytes()?);
        compare(&expected, reply, "tagged routed reply")
    }

    /// Assert the rejecting connector reported its own handshake failure.
    ///
    /// # Errors
    ///
    /// Returns an error when a different failure, or no failure, was stored.
    pub fn assert_handshake_failure(&self) -> TestResult {
        let Some(TestError::Msg(message)) = self.failure.as_ref() else {
            return Err(TestError::Msg(format!(
                "expected the connector's handshake failure, got {:?}",
                self.failure
            )));
        };
        verify_that!(message.as_str(), contains_substring(HANDSHAKE_REJECTED))
            .map_err(|failure| TestError::Msg(format!("handshake diagnostic: {failure}")))
    }

    /// Close the client and drain the server.
    ///
    /// # Errors
    ///
    /// Returns an error when either bounded step fails.
    pub fn close_and_drain(&mut self) -> TestResult {
        if let Some(client) = self.client.take() {
            self.runtime
                .block_on(async { timeout(STEP_TIMEOUT, client.close()).await })
                .map_err(|_| TestError::Msg("closing the protocol client timed out".to_owned()))?;
        }
        let Some(mut running) = self.running.take() else {
            return Ok(());
        };
        self.runtime
            .block_on(async { timeout(STEP_TIMEOUT, running.shutdown()).await })
            .map_err(|_| TestError::Msg("draining the server timed out".to_owned()))??;
        Ok(())
    }

    /// Require the captured address to refuse new connections.
    ///
    /// # Errors
    ///
    /// Returns an error when no address was captured or the listener remains.
    pub fn assert_captured_address_refused(&mut self) -> TestResult {
        let locked = self
            .observations
            .lock()
            .map_err(|_| TestError::Msg("the observations lock was poisoned".to_owned()))?;
        let addr = locked
            .addr
            .ok_or_else(|| TestError::Msg("no address was captured".to_owned()))?;
        self.runtime.block_on(wait_for_listener_release(addr))
    }
}

impl Drop for ServerConnectorWorld {
    fn drop(&mut self) {
        if let Some(client) = self.client.take() {
            self.runtime.block_on(client.close());
        }
        if let Some(mut running) = self.running.take() {
            drop(self.runtime.block_on(running.shutdown()));
        }
    }
}

/// Build the routed application with the observable tagging codec.
fn build_app() -> TestResult<ConnectorApp> {
    let handler: Handler<Envelope> = Arc::new(|_request: &Envelope| Box::pin(async {}));
    let app = WireframeApp::<BincodeSerializer, (), Envelope>::default()
        .route(ROUTE, handler)?
        .with_codec(TaggingCodec::new(MAX_FRAME_LENGTH));
    Ok(app)
}

/// Connect with the typed handshake and optionally exchange a routed request.
async fn login(
    addr: SocketAddr,
    observations: &Arc<Mutex<Observations>>,
    version: u16,
    request: Option<Envelope>,
) -> TestResult<(ProtocolClient, Option<Envelope>)> {
    if let Ok(mut guard) = observations.lock() {
        guard.addr = Some(addr);
    }
    let ack_slot = Arc::clone(observations);
    let tag_reader = Arc::clone(observations);
    let wire_client = WireframeClientBuilder::new()
        .with_preamble(TestPreamble::new(version))
        .preamble_timeout(STEP_TIMEOUT)
        .on_preamble_success(move |_preamble, stream| {
            let ack_reader = Arc::clone(&ack_slot);
            async move {
                let (ack, leftover) = read_preamble::<_, ConnectorAck>(stream)
                    .await
                    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
                if let Ok(mut guard) = ack_reader.lock() {
                    guard.ack = Some(ack);
                }
                Ok(leftover)
            }
            .boxed()
        })
        .after_receive(move |bytes: &mut BytesMut| strip_tag(&tag_reader, bytes))
        .connect(addr)
        .await?;
    if !observations.lock().is_ok_and(|guard| accepted(&guard)) {
        return Err(TestError::Msg(HANDSHAKE_REJECTED.to_owned()));
    }
    let mut client = ProtocolClient { inner: wire_client };
    let reply = match request {
        Some(pending) => Some(client.request(&pending).await?),
        None => None,
    };
    Ok((client, reply))
}

/// Record the version the server observed, ignoring a poisoned lock.
fn record_version(observations: &Mutex<Observations>, version: u16) {
    if let Ok(mut guard) = observations.lock() {
        guard.version = Some(version);
    }
}

/// Report whether the recorded acknowledgement accepted the login.
fn accepted(observations: &Observations) -> bool {
    observations.ack.as_ref().is_some_and(|ack| ack.accepted)
}

/// Record and remove the tag byte the tagging codec appended to a frame.
fn strip_tag(observations: &Mutex<Observations>, bytes: &mut BytesMut) {
    let Some(tag) = bytes.last().copied() else {
        return;
    };
    bytes.truncate(bytes.len() - 1);
    if let Ok(mut guard) = observations.lock() {
        guard.tag = Some(tag);
    }
}

/// Report a structured difference between an expected and observed value.
fn compare<T: std::fmt::Debug + PartialEq>(expected: &T, actual: &T, context: &str) -> TestResult {
    if expected == actual {
        return Ok(());
    }
    Err(TestError::Msg(format!(
        "{context} mismatch:\n{}",
        pretty_assertions::Comparison::new(expected, actual)
    )))
}
