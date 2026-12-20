//! Shared test infrastructure for client streaming response tests.
//!
//! Contains newtypes, the `TestStreamEnvelope` helper, `TestServer`, and
//! server/client factory functions used by the streaming test module.

use std::net::SocketAddr;

use bytes::Bytes;
use derive_more::{Display, From};
use futures::{SinkExt, StreamExt};
use rstest::fixture;
use tokio::net::TcpListener;
use tokio_util::codec::{Framed, LengthDelimitedCodec};

use crate::{
    app::Packet,
    client::WireframeClient,
    correlation::CorrelatableFrame,
    rewind_stream::RewindStream,
    serializer::{BincodeSerializer, Serializer},
    test_helpers::ServerTaskGuard,
    testkit::TestResult,
};

// ---------------------------------------------------------------------------
// Newtypes — eliminate integer soup
// ---------------------------------------------------------------------------

/// A correlation identifier used to match streaming requests to responses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Display, From)]
#[display("{_0}")]
pub(super) struct CorrelationId(u64);

impl CorrelationId {
    pub(super) const fn new(value: u64) -> Self { Self(value) }
    pub(super) const fn get(self) -> u64 { self.0 }
}

impl From<CorrelationId> for u64 {
    fn from(value: CorrelationId) -> Self { value.0 }
}

/// A message identifier used for routing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Display, From)]
#[display("{_0}")]
pub(super) struct MessageId(u32);

impl MessageId {
    pub(super) const fn new(value: u32) -> Self { Self(value) }
    pub(super) const fn get(self) -> u32 { self.0 }
}

impl From<MessageId> for u32 {
    fn from(value: MessageId) -> Self { value.0 }
}

/// Payload bytes carried by a test frame.
#[derive(Clone, Debug, PartialEq, Eq, From)]
pub(super) struct Payload(Vec<u8>);

impl Payload {
    pub(super) fn new(data: Vec<u8>) -> Self { Self(data) }
    pub(super) fn into_inner(self) -> Vec<u8> { self.0 }
}

impl AsRef<[u8]> for Payload {
    fn as_ref(&self) -> &[u8] { &self.0 }
}

// ---------------------------------------------------------------------------
// TestStreamEnvelope
// ---------------------------------------------------------------------------

/// Terminator message ID used by the test protocol.
pub(super) const TERMINATOR_ID: MessageId = MessageId::new(0);

/// A test envelope that treats `id == 0` as a stream terminator.
#[derive(bincode::Decode, bincode::Encode, Debug, Clone, PartialEq, Eq)]
pub(super) struct TestStreamEnvelope {
    pub id: u32,
    pub correlation_id: Option<u64>,
    pub payload: Vec<u8>,
}

impl CorrelatableFrame for TestStreamEnvelope {
    fn correlation_id(&self) -> Option<u64> { self.correlation_id }

    fn set_correlation_id(&mut self, cid: Option<u64>) { self.correlation_id = cid; }
}

impl Packet for TestStreamEnvelope {
    fn id(&self) -> u32 { self.id }

    fn into_parts(self) -> crate::app::PacketParts {
        crate::app::PacketParts::new(self.id, self.correlation_id, self.payload)
    }

    fn from_parts(parts: crate::app::PacketParts) -> Self {
        Self {
            id: parts.id(),
            correlation_id: parts.correlation_id(),
            payload: parts.into_payload(),
        }
    }

    fn is_stream_terminator(&self) -> bool { self.id == TERMINATOR_ID.get() }
}

impl TestStreamEnvelope {
    pub(super) fn data(id: MessageId, correlation_id: CorrelationId, payload: Payload) -> Self {
        Self {
            id: id.get(),
            correlation_id: Some(correlation_id.get()),
            payload: payload.into_inner(),
        }
    }

    /// Build a terminator stamped with `correlation_id`.
    pub(super) fn terminator(correlation_id: CorrelationId) -> Self {
        Self::end_of_stream(Some(correlation_id))
    }

    /// Build a terminator that carries no correlation identifier, the shape a
    /// protocol's `stream_end_frame` may emit.
    pub(super) fn terminator_without_correlation() -> Self { Self::end_of_stream(None) }

    /// Build an end-of-stream frame with the given optional correlation.
    fn end_of_stream(correlation_id: Option<CorrelationId>) -> Self {
        Self {
            id: TERMINATOR_ID.get(),
            correlation_id: correlation_id.map(CorrelationId::get),
            payload: Vec::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// Test infrastructure
// ---------------------------------------------------------------------------

/// Convenience alias for the test client type.
pub(super) type TestClient =
    WireframeClient<BincodeSerializer, RewindStream<tokio::net::TcpStream>>;

/// Context for a streaming test: the server address and guarded ownership of
/// the server task.
///
/// The task is a scripted server whose serve loop ends when the client
/// disconnects. Tests drive their complete client work through
/// [`TestServer::run`] or [`TestServer::run_with_client`], which join the
/// server on success and abort and await it on error or panic. Dropping an
/// unrun server falls back to the guard's abort-on-drop, the cancellation path
/// for a test that never reached its own cleanup.
pub(super) struct TestServer {
    pub addr: SocketAddr,
    handle: ServerTaskGuard<()>,
}

impl TestServer {
    /// Construct a `TestServer` from a pre-spawned task handle.
    pub(super) fn from_handle(addr: SocketAddr, handle: tokio::task::JoinHandle<()>) -> Self {
        Self {
            addr,
            handle: ServerTaskGuard::new(handle),
        }
    }

    /// Run `body` against the server's address, then join the server.
    ///
    /// Connection setup, the test's assertions and the client's last use all
    /// belong inside `body`: that is what puts their errors and panics under
    /// the guard. The callback that builds `body` is invoked inside the guarded
    /// future too, so even a synchronous panic while constructing it aborts
    /// and awaits the server before resuming. On a body error or panic the
    /// server is aborted and awaited before the original outcome continues, so
    /// an early `?` never falls back to the guard's abort-only `Drop`.
    ///
    /// # Errors
    ///
    /// Returns the body's own error unchanged, or a
    /// [`TestError`](crate::testkit::TestError) when the server panicked after a
    /// successful body.
    pub(super) async fn run<T, Fut, F>(self, body: F) -> TestResult<T>
    where
        Fut: std::future::Future<Output = TestResult<T>>,
        F: FnOnce(SocketAddr) -> Fut,
    {
        let addr = self.addr;
        let (value, ()) = self
            .handle
            .run_and_join(async move { body(addr).await })
            .await?;
        Ok(value)
    }

    /// Run `body` with a connected default client, then join the server.
    ///
    /// The client connection is created inside the guarded future, so a
    /// connection failure aborts and awaits the server before returning the
    /// error, exactly as a body error or panic does.
    ///
    /// # Errors
    ///
    /// Returns the connection or body error unchanged, or a
    /// [`TestError`](crate::testkit::TestError) when the server panicked after a
    /// successful body.
    pub(super) async fn run_with_client<T, Fut, F>(self, body: F) -> TestResult<T>
    where
        Fut: std::future::Future<Output = TestResult<T>>,
        F: FnOnce(TestClient) -> Fut,
    {
        self.run(|addr| async move {
            let client = create_test_client(addr).await?;
            body(client).await
        })
        .await
    }
}

/// Serialize a `TestStreamEnvelope` to bytes for transmission.
///
/// # Errors
/// Returns an error if serialization fails.
fn serialize_envelope(envelope: &TestStreamEnvelope) -> TestResult<Bytes> {
    Ok(Bytes::from(BincodeSerializer.serialize(envelope)?))
}

/// Spawn a test server that sends a sequence of pre-built frames.
///
/// When `close_without_terminator` is `true`, the connection is dropped after
/// sending the frames (simulating an unexpected disconnect). When `false`, the
/// frames are sent as-is — the caller is responsible for including a
/// terminator in the `frames` vec when normal termination is desired.
///
/// # Errors
/// Returns an error if the TCP listener cannot be bound.
pub(super) async fn spawn_test_server(
    frames: Vec<TestStreamEnvelope>,
    close_without_terminator: bool,
) -> TestResult<TestServer> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;

    let handle = tokio::spawn(async move {
        let Ok((tcp, _)) = listener.accept().await else {
            return;
        };
        let mut transport = Framed::new(tcp, LengthDelimitedCodec::new());

        // Read one request frame (the client's request), then send the
        // pre-built sequence.
        let _request = transport.next().await;

        for frame in &frames {
            let Ok(encoded) = serialize_envelope(frame) else {
                break;
            };
            if transport.send(encoded).await.is_err() {
                break;
            }
        }

        if close_without_terminator {
            // Connection is dropped here — no terminator sent.
        }
    });

    Ok(TestServer::from_handle(addr, handle))
}

/// Spawn a test server that sends a frame with a mismatched correlation ID.
///
/// # Errors
/// Returns an error if the TCP listener cannot be bound.
pub(super) async fn spawn_mismatch_server(
    wrong_correlation_id: CorrelationId,
) -> TestResult<TestServer> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;

    let handle = tokio::spawn(async move {
        let Ok((tcp, _)) = listener.accept().await else {
            return;
        };
        let mut transport = Framed::new(tcp, LengthDelimitedCodec::new());

        let _request = transport.next().await;

        let bad_frame = TestStreamEnvelope::data(
            MessageId::new(1),
            wrong_correlation_id,
            Payload::new(vec![99]),
        );
        let Ok(encoded) = serialize_envelope(&bad_frame) else {
            return;
        };
        drop(transport.send(encoded).await);
    });

    Ok(TestServer::from_handle(addr, handle))
}

/// Spawn a test server that sends invalid bytes (for decode-error testing).
///
/// # Errors
/// Returns an error if the TCP listener cannot be bound.
pub(super) async fn spawn_malformed_server() -> TestResult<TestServer> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;

    let handle = tokio::spawn(async move {
        let Ok((tcp, _)) = listener.accept().await else {
            return;
        };
        let mut transport = Framed::new(tcp, LengthDelimitedCodec::new());

        // Read request.
        let _request = transport.next().await;

        // Send truncated/invalid bytes that cannot be decoded.
        let invalid_bytes = Bytes::from_static(b"\xff\xff\xff");
        drop(transport.send(invalid_bytes).await);
    });

    Ok(TestServer::from_handle(addr, handle))
}

/// Create a connected `WireframeClient` for the given address.
///
/// # Errors
/// Returns an error if the connection fails.
pub(super) async fn create_test_client(addr: SocketAddr) -> TestResult<TestClient> {
    Ok(WireframeClient::builder().connect(addr).await?)
}

/// Spawn a scripted server and run `body` with a connected default client.
///
/// The connection setup, client work and assertions all run inside the
/// server's guarded body, so every error or panic aborts and awaits the server
/// before propagating.
///
/// # Errors
/// Returns an error if server setup, the client connection, the body, or the
/// server join fails.
pub(super) async fn run_scripted_stream<T, Fut, F>(
    frames: Vec<TestStreamEnvelope>,
    body: F,
) -> TestResult<T>
where
    Fut: std::future::Future<Output = TestResult<T>>,
    F: FnOnce(TestClient) -> Fut,
{
    let server = spawn_test_server(frames, false).await?;
    server.run_with_client(body).await
}

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

/// Fixed test correlation identifier shared by all streaming tests.
#[rustfmt::skip]
#[fixture]
pub(super) fn correlation_id() -> CorrelationId {
    CorrelationId::new(42)
}

#[cfg(test)]
#[path = "streaming_infra_tests.rs"]
mod tests;
