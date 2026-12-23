//! Compose a ready server with a caller-supplied connector.
//!
//! [`spawn_wireframe_server_and_connect`] starts a configured, unbound server
//! exactly as [`spawn_wireframe_server`] does, then runs one caller-supplied
//! asynchronous connector against the ready address. On success it transfers
//! the running handle and the connector's value to the caller together. On
//! failure it stops the server and awaits its drain, bounded by the server's
//! configured shutdown timeout (five seconds by default), before resolving. A
//! timed-out drain returns a combined error, and work already in flight may
//! outlive the call.
//!
//! The connector owns every protocol-specific step: it receives the loopback
//! address and returns whatever client type the caller needs. The helper adds
//! no bound on that client, its future, or the closure beyond one-shot use, so
//! a borrowed, non-`Clone`, or non-`Send` client composes here.
//!
//! # Examples
//!
//! ```rust
//! use wireframe::{app::WireframeApp, server::WireframeServer};
//! use wireframe_testing::{TestResult, spawn_wireframe_server_and_connect};
//!
//! #[tokio::main(flavor = "current_thread")]
//! async fn main() -> TestResult<()> {
//!     let (mut server, peer) = spawn_wireframe_server_and_connect(
//!         WireframeServer::new(|| -> WireframeApp { WireframeApp::default() }),
//!         |addr| async move { Ok(tokio::net::TcpStream::connect(addr).await?) },
//!     )
//!     .await?;
//!     drop(peer);
//!     server.shutdown().await?;
//!     Ok(())
//! }
//! ```

use std::{
    future::Future,
    net::SocketAddr,
    panic::{AssertUnwindSafe, resume_unwind},
};

use futures::FutureExt as _;
use wireframe::{
    app::{Envelope, Packet},
    codec::FrameCodec,
    frame::FrameMetadata,
    message::{DecodeWith, EncodeWith},
    preamble::Preamble,
    serializer::Serializer,
    server::{AppFactory, Unbound, WireframeServer},
};

use super::{RunningWireframeServer, lifecycle::spawn_wireframe_server};
use crate::{TestError, TestResult};

/// Start a server and connect a caller-supplied client to its ready address.
///
/// The server is configured entirely by the caller, exactly as for
/// [`spawn_wireframe_server`]. The connector is called once, after readiness,
/// with the address reported by the returned handle.
///
/// # Errors
///
/// Returns the startup error unchanged when the server cannot start, before
/// the connector runs. If the connector fails, the server is stopped and its
/// drain awaited under the configured shutdown timeout (five seconds by
/// default). A clean drain returns the connector's own error unchanged; a
/// failed or timed-out drain returns [`TestError::Msg`] naming the connector
/// failure first and the shutdown failure second.
pub async fn spawn_wireframe_server_and_connect<F, T, Ser, Ctx, E, Codec, C, Connect, Fut>(
    server: WireframeServer<F, T, Unbound, Ser, Ctx, E, Codec>,
    connect: Connect,
) -> TestResult<(RunningWireframeServer, C)>
where
    F: AppFactory<Ser, Ctx, E, Codec>,
    T: Preamble,
    Ser: Serializer + FrameMetadata<Frame = Envelope> + Send + Sync + 'static,
    Ctx: Send + 'static,
    E: Packet + 'static,
    Codec: FrameCodec,
    Envelope: DecodeWith<Ser> + EncodeWith<Ser>,
    Connect: FnOnce(SocketAddr) -> Fut,
    Fut: Future<Output = TestResult<C>>,
{
    let running = spawn_wireframe_server(server).await?;
    connect_ready(running, connect)
        .await
        .map_err(ConnectFailure::into_test_error)
}

/// A connector failure together with the outcome of cleaning up the server.
///
/// The shared operation keeps both errors separate so each public entry point
/// applies its own contract: the generic helper reports a clean drain's
/// primary error unchanged and a dual failure as one message, while the
/// default-client pair always keeps its historical primary error.
pub(crate) struct ConnectFailure {
    /// The connector's own failure, which callers must observe first.
    pub(crate) primary: TestError,
    /// The shutdown failure, present only when the drain did not complete.
    pub(crate) shutdown: Option<TestError>,
}

impl ConnectFailure {
    /// Project the failure for the generic helper's public contract.
    #[must_use]
    pub(crate) fn into_test_error(self) -> TestError {
        match self.shutdown {
            None => self.primary,
            Some(shutdown) => TestError::Msg(format!(
                "connector failed: {}; server shutdown also failed: {shutdown}",
                self.primary
            )),
        }
    }

    /// Project the failure for the pair's historical error contract.
    ///
    /// The pair predates the connector, so a failed client connection has
    /// always surfaced as the client's own error; a cleanup failure cannot
    /// replace it without changing what existing callers match.
    #[must_use]
    pub(crate) fn into_primary(self) -> TestError { self.primary }
}

/// Run a connector against a ready server, draining the server if it fails.
///
/// This is the ready-handle half shared with the default-client pair. Startup,
/// its cancellation guard, and each caller's error projection stay with the
/// caller. On failure the handle is shut down exactly once, and both errors
/// are returned separately so the projection can preserve the caller's
/// historical contract.
pub(crate) async fn connect_ready<C, Connect, Fut>(
    mut server: RunningWireframeServer,
    connect: Connect,
) -> Result<(RunningWireframeServer, C), ConnectFailure>
where
    Connect: FnOnce(SocketAddr) -> Fut,
    Fut: Future<Output = TestResult<C>>,
{
    let addr = server.local_addr();
    // The connector may panic as well as return an error. Catching the panic
    // lets the server drain first, so a panicking connector never leaves a
    // serve loop running behind the resumed payload.
    match AssertUnwindSafe(async move { connect(addr).await })
        .catch_unwind()
        .await
    {
        Ok(Ok(client)) => Ok((server, client)),
        Ok(Err(primary)) => {
            let shutdown = server.shutdown().await.err();
            Err(ConnectFailure { primary, shutdown })
        }
        Err(payload) => {
            drop(server.shutdown().await);
            resume_unwind(payload)
        }
    }
}

#[cfg(test)]
#[path = "connector_tests.rs"]
mod tests;
