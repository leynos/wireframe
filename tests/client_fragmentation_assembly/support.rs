//! Shared fixtures for the client fragmentation and assembly TCP tests.

use std::{io, net::SocketAddr, sync::Arc};

use futures::SinkExt;
use tokio::{net::TcpListener, task::JoinHandle};
use tokio_util::codec::{Framed, LengthDelimitedCodec};
use wireframe::{
    client::WireframeClient,
    rewind_stream::RewindStream,
    serializer::BincodeSerializer,
    test_helpers::TestAssembler,
};
use wireframe_testing::{CommonTestApp, CommonTestEnvelope, TestResult, echo_handler};

/// Client type produced by the raw-server fixtures.
pub(crate) type AssemblingClient =
    WireframeClient<BincodeSerializer, RewindStream<tokio::net::TcpStream>>;

/// App factory that enables transport fragmentation on every connection.
pub(crate) fn fragmenting_factory(
    counter: &Arc<std::sync::atomic::AtomicUsize>,
) -> impl Fn() -> TestResult<CommonTestApp> + Send + Sync + Clone + 'static {
    let handler = echo_handler(counter);
    move || {
        let app = CommonTestApp::new()?;
        Ok(app.route(1, handler.clone())?.enable_fragmentation())
    }
}

/// A loopback server that writes prepared envelope frames.
pub(crate) struct RawServer {
    /// Address the client connects to.
    pub(crate) addr: SocketAddr,
    handle: Option<JoinHandle<io::Result<()>>>,
}

impl RawServer {
    /// Abort the server task if it is still running.
    pub(crate) fn abort(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

impl Drop for RawServer {
    fn drop(&mut self) { self.abort(); }
}

/// Start a server that writes `frames` as length-delimited payloads.
///
/// When `hold_open` is set the server keeps the connection open after writing,
/// so a client waiting for a completing frame can exercise its assembly
/// deadline. Otherwise it closes once the frames are flushed.
pub(crate) async fn spawn_writer(frames: Vec<Vec<u8>>, hold_open: bool) -> TestResult<RawServer> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let handle = tokio::spawn(async move {
        let (tcp, _peer) = listener.accept().await?;
        let mut transport = Framed::new(tcp, LengthDelimitedCodec::new());
        for frame in frames {
            // `SinkExt::send` flushes, so each frame is on the wire before the
            // next loop iteration.
            transport.send(bytes::Bytes::from(frame)).await?;
        }
        if hold_open {
            // Keep the connection open until the test drops this handle. A
            // pending future is cancelled immediately on abort, unlike a long
            // sleep that would delay the test's teardown.
            std::future::pending::<()>().await;
        }
        Ok(())
    });
    Ok(RawServer {
        addr,
        handle: Some(handle),
    })
}

/// Connect a client that assembles protocol-defined multi-frame messages.
pub(crate) async fn connect_with_assembler(addr: SocketAddr) -> TestResult<AssemblingClient> {
    Ok(WireframeClient::builder()
        .with_message_assembler(TestAssembler)
        .connect(addr)
        .await?)
}

/// Connect a client that assembles with an explicitly bounded configuration.
pub(crate) async fn connect_with_bounded_assembler(
    addr: SocketAddr,
    config: wireframe::fragment::FragmentationConfig,
) -> TestResult<AssemblingClient> {
    Ok(WireframeClient::builder()
        .fragmentation(Some(config))
        .with_message_assembler(TestAssembler)
        .connect(addr)
        .await?)
}

/// Serialize a test envelope for the default client framing.
pub(crate) fn envelope_frame(envelope: &CommonTestEnvelope) -> TestResult<Vec<u8>> {
    use wireframe::serializer::Serializer;

    Ok(BincodeSerializer.serialize(envelope)?)
}
