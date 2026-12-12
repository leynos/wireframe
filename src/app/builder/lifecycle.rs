//! Connection lifecycle hook configuration for `WireframeApp`.

use std::future::Future;

use super::WireframeApp;
use crate::{
    app::{Packet, error::Result},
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
    /// lifetime.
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
        SetupFn: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = C2> + Send + 'static,
        C2: Send + 'static,
    {
        Ok(self.rebuild_with_connection_state(Some(Box::new(move || Box::pin(f())))))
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
