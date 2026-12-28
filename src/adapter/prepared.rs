//! Prepared native application served by the accept loop.
//!
//! [`PreparedNativeApp`] is the native counterpart of
//! [`PreparedApp`](crate::app::PreparedApp): it holds the shared adapter,
//! framing, handler and lifecycle hooks, and serves each accepted connection
//! through the shared connection lifecycle. Callers that own a transport can
//! use [`PreparedNativeApp::handle_connection_result`] directly.

use std::io;

#[cfg(not(loom))]
use futures::future::BoxFuture;
use tokio::io::{AsyncRead, AsyncWrite};

use super::{
    NativeAdapter,
    NativeFraming,
    NativeHandler,
    NativeLimits,
    app::NativeApp,
    driver::{NativeDriver, NativeDriverParts},
    ticket::GenerationSource,
};
use crate::{
    app::{
        ConnectionTeardown,
        SetupHook,
        connection_lifecycle::{LifecycleContext, run_connection_lifecycle},
        report_outcome,
    },
    close::ConnectionStop,
    hooks::ConnectionOrigin,
    push::PushQueuesBuilder,
    session::SessionRegistry,
};

/// Test-support handle for requesting a drain on one native connection.
///
/// It wraps the crate-private [`DrainSignal`](crate::close::DrainSignal) so a
/// harness that owns the transport can drive the connection's drain path
/// directly. Production callers request a drain through a server's
/// `stop_with_drain`.
#[cfg(all(any(test, feature = "test-support"), not(loom)))]
#[doc(hidden)]
#[derive(Clone, Debug, Default)]
pub struct ConnectionDrain {
    /// Signal shared with the connection driver.
    drain: crate::close::DrainSignal,
}

#[cfg(all(any(test, feature = "test-support"), not(loom)))]
impl ConnectionDrain {
    /// Request that the connection finish accepted work and close within
    /// `deadline`.
    ///
    /// Returns `true` when this is the first request; a later request leaves
    /// the first deadline in force.
    #[must_use]
    pub fn request(&self, deadline: std::time::Duration) -> bool { self.drain.request(deadline) }
}

/// A prepared native application that can serve connections.
pub struct PreparedNativeApp<A, Fr, H, C = ()>
where
    A: NativeAdapter,
    Fr: NativeFraming<Inbound = A::Inbound, Outbound = A::Outbound>,
    H: NativeHandler<A>,
{
    /// Protocol adapter shared across connections.
    adapter: std::sync::Arc<A>,
    /// Framing factory shared across connections.
    framing: std::sync::Arc<Fr>,
    /// Application handler shared across connections.
    handler: std::sync::Arc<H>,
    /// Optional setup hook producing the lent connection state.
    setup: Option<std::sync::Arc<SetupHook<C>>>,
    /// Optional teardown hook consuming that state at most once.
    teardown: Option<std::sync::Arc<ConnectionTeardown<C>>>,
    /// Driver limits applied to every connection.
    limits: NativeLimits,
    /// Push-queue template used to publish each connection.
    push_queues: PushQueuesBuilder<()>,
    /// Registry each connection registers its push handle with.
    session_registry: std::sync::Arc<SessionRegistry<()>>,
    /// Source of ledger generations for each connection's pending table.
    generation_source: GenerationSource,
}

impl<A, Fr, H, C> PreparedNativeApp<A, Fr, H, C>
where
    A: NativeAdapter,
    Fr: NativeFraming<Inbound = A::Inbound, Outbound = A::Outbound>,
    H: NativeHandler<A>,
    C: Send + 'static,
{
    /// Prepare a native application once for a server run.
    pub(crate) fn from_app(app: NativeApp<A, Fr, H, C>) -> Self {
        let (adapter, framing, handler, setup, teardown, limits, generation_source) =
            app.into_parts();
        Self {
            adapter,
            framing,
            handler,
            setup,
            teardown,
            limits,
            push_queues: PushQueuesBuilder::default(),
            session_registry: std::sync::Arc::new(SessionRegistry::new()),
            generation_source,
        }
    }

    /// Serve one connection under the supplied stop signals and origin.
    pub(crate) async fn handle_connection_with<W>(
        &self,
        stream: W,
        stop: ConnectionStop,
        origin: ConnectionOrigin,
    ) -> io::Result<()>
    where
        W: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        let lifecycle = LifecycleContext {
            setup: self.setup.as_deref(),
            teardown: self.teardown.as_deref(),
            push_queues: &self.push_queues,
            session_registry: &self.session_registry,
            shutdown: &stop.shutdown,
            drain: &stop.drain,
            origin,
        };
        let parts =
            NativeDriverParts::new(&self.adapter, &self.framing, &self.handler, self.limits);
        let mut driver = NativeDriver::new(&parts, stop.clone(), self.generation_source);
        report_outcome(
            run_connection_lifecycle::<C, (), _, _>(stream, lifecycle, &mut driver).await,
        )
    }

    /// Serve one connection on a transport the caller owns.
    ///
    /// # Errors
    ///
    /// Returns an [`io::Error`] if stream processing or handler execution
    /// fails.
    pub async fn handle_connection_result<W>(&self, stream: W) -> io::Result<()>
    where
        W: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        self.handle_connection_with(
            stream,
            ConnectionStop::default(),
            ConnectionOrigin::default(),
        )
        .await
    }

    /// Serve one connection on a caller-owned transport with an injectable
    /// shutdown signal.
    ///
    /// This is a test-support seam: it lets a harness drive the connection
    /// stop path over an in-memory stream without binding a socket. Production
    /// callers should use [`Self::handle_connection_result`] or host the app
    /// on a server.
    ///
    /// # Errors
    ///
    /// Returns an [`io::Error`] if stream processing or handler execution
    /// fails.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub async fn handle_connection_with_shutdown<W>(
        &self,
        stream: W,
        shutdown: tokio_util::sync::CancellationToken,
    ) -> io::Result<()>
    where
        W: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        let stop = ConnectionStop {
            shutdown,
            drain: crate::close::DrainSignal::default(),
        };
        self.handle_connection_with(stream, stop, ConnectionOrigin::default())
            .await
    }

    /// Serve one connection on a caller-owned transport with an injectable
    /// drain signal.
    ///
    /// This is a test-support seam for driving the graceful drain path over an
    /// in-memory stream, including a write that is pending when the drain is
    /// requested. Production callers request a drain through a server's
    /// `stop_with_drain`.
    ///
    /// # Errors
    ///
    /// Returns an [`io::Error`] if stream processing or handler execution
    /// fails.
    #[cfg(all(any(test, feature = "test-support"), not(loom)))]
    #[doc(hidden)]
    pub async fn handle_connection_with_drain<W>(
        &self,
        stream: W,
        drain: ConnectionDrain,
    ) -> io::Result<()>
    where
        W: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        let stop = ConnectionStop {
            shutdown: tokio_util::sync::CancellationToken::new(),
            drain: drain.drain,
        };
        self.handle_connection_with(stream, stop, ConnectionOrigin::default())
            .await
    }
}

#[cfg(not(loom))]
impl<A, Fr, H, C> crate::server::connection_service::sealed::Sealed
    for PreparedNativeApp<A, Fr, H, C>
where
    A: NativeAdapter,
    Fr: NativeFraming<Inbound = A::Inbound, Outbound = A::Outbound>,
    H: NativeHandler<A>,
    C: Send + Sync + 'static,
{
}

#[cfg(not(loom))]
impl<A, Fr, H, C> crate::server::ConnectionService for PreparedNativeApp<A, Fr, H, C>
where
    A: NativeAdapter,
    Fr: NativeFraming<Inbound = A::Inbound, Outbound = A::Outbound>,
    H: NativeHandler<A>,
    C: Send + Sync + 'static,
{
    fn serve(
        &self,
        stream: crate::rewind_stream::RewindStream<tokio::net::TcpStream>,
        context: crate::server::ConnectionServiceContext,
    ) -> BoxFuture<'_, io::Result<()>> {
        let crate::server::ConnectionServiceContext { stop, origin } = context;
        Box::pin(self.handle_connection_with(stream, stop, origin))
    }
}

#[cfg(not(loom))]
impl<A, Fr, H, C> crate::server::application::sealed::Sealed for NativeApp<A, Fr, H, C>
where
    A: NativeAdapter,
    Fr: NativeFraming<Inbound = A::Inbound, Outbound = A::Outbound>,
    H: NativeHandler<A>,
    C: Send + Sync + 'static,
{
}

#[cfg(not(loom))]
impl<A, Fr, H, C> crate::server::ServerApplication for NativeApp<A, Fr, H, C>
where
    A: NativeAdapter,
    Fr: NativeFraming<Inbound = A::Inbound, Outbound = A::Outbound>,
    H: NativeHandler<A>,
    C: Send + Sync + 'static,
{
    fn prepare(
        self,
    ) -> BoxFuture<
        'static,
        Result<std::sync::Arc<dyn crate::server::ConnectionService>, crate::app::PrepareError>,
    > {
        Box::pin(async move {
            let prepared = PreparedNativeApp::from_app(self);
            Ok(std::sync::Arc::new(prepared)
                as std::sync::Arc<dyn crate::server::ConnectionService>)
        })
    }
}
