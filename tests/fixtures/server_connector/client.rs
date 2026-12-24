//! Protocol client lifecycle used by the connector BDD world.

use super::{
    BincodeSerializer,
    Envelope,
    RewindStream,
    RunningWireframeServer,
    TcpStream,
    TestResult,
    WireframeClient,
};

/// Caller-defined protocol client returned by the connector.
pub(super) struct ProtocolClient {
    /// Default Wireframe client carrying the framed transport.
    pub(super) inner: WireframeClient<BincodeSerializer, RewindStream<TcpStream>, ()>,
}

impl ProtocolClient {
    /// Send one routed request and return the decoded reply.
    pub(super) async fn request(&mut self, request: &Envelope) -> TestResult<Envelope> {
        Ok(self.inner.call(request).await?)
    }

    /// Close the client, running any registered teardown hooks.
    pub(super) async fn close(self) { self.inner.close().await; }

    /// Close this client and settle an unexpectedly returned server.
    pub(super) async fn close_with_server(self, mut running: RunningWireframeServer) {
        self.close().await;
        let _cleanup = running.shutdown().await;
    }
}
