//! Connection lifecycle hook configuration for `WireframeApp`.

use std::future::Future;

use super::WireframeApp;
use crate::{
    app::{ConnectionView, Packet, error::Result, lifecycle::SetupHook},
    codec::FrameCodec,
    serializer::Serializer,
};

impl<S, C, E, F> WireframeApp<S, C, E, F>
where
    S: Serializer + Send + Sync,
    C: Send + 'static,
    E: Packet,
    F: FrameCodec,
{
    /// Register a callback invoked when a new connection is established.
    ///
    /// The callback can perform authentication or other setup tasks and
    /// returns connection-specific state stored for the connection's
    /// lifetime. It receives a [`ConnectionView`] carrying the connection's
    /// [`ConnectionId`](crate::session::ConnectionId) and peer address; the
    /// connection's push handle is already published under that identifier
    /// in the [`SessionRegistry`](crate::session::SessionRegistry), so setup
    /// may look it up. The view lends no state during setup.
    ///
    /// Nothing drains the connection's push queues until setup returns, so a
    /// frame pushed from setup is held and written once the connection
    /// starts. A push that fits the configured capacity is accepted. A push
    /// that finds the queue full cannot wait for room, because only the end
    /// of setup can make any: `push_high_priority` and `push_low_priority`
    /// return [`PushError::QueueFull`](crate::push::PushError::QueueFull) at
    /// once, and [`PushHandle::try_push`](crate::push::PushHandle::try_push)
    /// applies its policy as usual. The refused frame is not queued. The same
    /// holds for any other task that pushes to this connection before its
    /// setup has returned.
    ///
    /// Because the connection is published first, it can also be asked to
    /// close while setup is still running. An immediate close, a graceful
    /// close whose deadline passes, or a server drain whose deadline passes
    /// drops the setup future and ends the connection. Setup produced no
    /// value in that case, so teardown does not run.
    ///
    /// The returned value is lent to every route handler, streaming handler,
    /// and middleware invocation on the connection through
    /// [`ConnectionView::state`], and is then handed by value to
    /// [`on_connection_teardown`](Self::on_connection_teardown). Handlers
    /// share it, so it must be `Sync`; give it interior mutability when
    /// handlers need to change it.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use std::{net::SocketAddr, sync::Arc};
    ///
    /// use wireframe::app::{ConnectionView, Envelope, Handler, WireframeApp};
    ///
    /// struct Session {
    ///     peer: Option<SocketAddr>,
    /// }
    ///
    /// # fn build() -> wireframe::app::Result<()> {
    /// let whoami: Handler<Envelope> = Arc::new(|_request, connection| {
    ///     Box::pin(async move {
    ///         let _peer = connection
    ///             .state::<Session>()
    ///             .and_then(|session| session.peer);
    ///     })
    /// });
    /// let app: WireframeApp = WireframeApp::new()?;
    /// let _app = app
    ///     .on_connection_setup(|connection: ConnectionView<'static>| async move {
    ///         Session {
    ///             peer: connection.peer_addr(),
    ///         }
    ///     })?
    ///     .route(1, whoami)?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Type Parameters
    ///
    /// This method changes the connection state type parameter from `C` to `C2`.
    /// This means that any subsequent builder methods will operate on the new connection state type
    /// `C2`. Be aware of this type transition when chaining builder methods.
    ///
    /// Because teardown callbacks receive the connection state, this transition
    /// clears any teardown callback registered for the previous `C` type.
    /// Register teardown after setup when both hooks are needed.
    ///
    /// # Errors
    ///
    /// This function always succeeds currently but uses [`Result`] for
    /// consistency with other builder methods.
    pub fn on_connection_setup<SetupFn, Fut, C2>(
        self,
        f: SetupFn,
    ) -> Result<WireframeApp<S, C2, E, F>>
    where
        SetupFn: Fn(ConnectionView<'static>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = C2> + Send + 'static,
        C2: Send + Sync + 'static,
    {
        let setup = SetupHook::new(Box::new(move |connection| Box::pin(f(connection))));
        Ok(self.rebuild_with_connection_state(Some(setup)))
    }

    /// Register a callback invoked when a connection is closed.
    ///
    /// The callback receives the connection state produced by
    /// [`on_connection_setup`](Self::on_connection_setup).
    ///
    /// After registration, once setup has produced state, teardown runs
    /// exactly once after the connection stops processing. This holds for
    /// clean completion, stream-processing errors such as malformed frames or
    /// failed sends, and a handler panic caught by the connection runtime.
    /// Setup completes before the connection's framing state is created, and
    /// the transport is released before teardown runs, so a callback may wait
    /// for the peer to observe closure.
    ///
    /// It also holds when the server closes the connection itself: through
    /// [`PushHandle::close`](crate::push::PushHandle::close),
    /// [`SessionRegistry::close`](crate::session::SessionRegistry::close),
    /// [`Response::close_after`](crate::response::Response::close_after), or
    /// `ServerShutdown::stop_with_drain`.
    /// A caller awaiting [`PushHandle::close`](crate::push::PushHandle::close)
    /// or [`SessionRegistry::close`](crate::session::SessionRegistry::close)
    /// is released once the transport has been dropped, which may be before
    /// teardown has finished. `ServerShutdown::drained` is different: it waits
    /// for every tracked connection task, and so for teardown.
    ///
    /// Teardown is skipped when setup was absent, failed, or never completed,
    /// and when the connection future is dropped or aborted before processing
    /// stops. A panic during setup or teardown is not retried, and builds
    /// using `panic = "abort"` cannot recover a handler panic. See
    /// [ADR-012](https://github.com/leynos/wireframe/blob/main/docs/adrs/adr-0012-prepared-application-templates-and-connection-local-runtimes.md)
    /// for the full contract.
    ///
    /// # Errors
    ///
    /// This function always succeeds currently but uses [`Result`] for
    /// consistency with other builder methods.
    pub fn on_connection_teardown<TeardownFn, Fut>(mut self, f: TeardownFn) -> Result<Self>
    where
        TeardownFn: Fn(C) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.on_disconnect = Some(Box::new(move |c| Box::pin(f(c))));
        Ok(self)
    }
}
