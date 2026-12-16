//! Connection lifecycle hooks for `WireframeApp`.

use std::{any::Any, future::Future, pin::Pin};

use super::connection_view::{ConnectionView, LentState, StateLender};

/// Callback invoked when a connection is established.
///
/// The callback receives a [`ConnectionView`] naming the connection it is
/// building state for. The view lends no state, because the value does not
/// exist until the callback returns it.
///
/// # Examples
///
/// ```rust,no_run
/// use wireframe::app::ConnectionSetup;
/// let setup: Box<ConnectionSetup<String>> =
///     Box::new(|connection| Box::pin(async move { format!("{:?}", connection.peer_addr()) }));
/// ```
pub type ConnectionSetup<C> =
    dyn Fn(ConnectionView<'static>) -> Pin<Box<dyn Future<Output = C> + Send>> + Send + Sync;

/// A registered setup callback and the means to lend what it produces.
///
/// The two travel together because lending needs the state type to be
/// `Sync`, and the only place that type is named is the registration that
/// supplies the callback. Capturing the erasing function there keeps every
/// other `C` bound in the crate at `Send + 'static`.
pub(crate) struct SetupHook<C> {
    /// Callback that builds one connection's state.
    setup: Box<ConnectionSetup<C>>,
    /// Erases a borrow of that state so handlers can downcast it.
    lend: StateLender<C>,
}

impl<C> SetupHook<C>
where
    C: Any + Send + Sync,
{
    /// Pair a setup callback with the lender for its state type.
    pub(crate) fn new(setup: Box<ConnectionSetup<C>>) -> Self {
        Self {
            setup,
            lend: |state| state,
        }
    }
}

impl<C> SetupHook<C> {
    /// Build the state for the connection `connection` names.
    pub(crate) fn run(
        &self,
        connection: ConnectionView<'static>,
    ) -> Pin<Box<dyn Future<Output = C> + Send>> {
        (self.setup)(connection)
    }

    /// Return the function that lends this hook's state to handlers.
    pub(crate) const fn lender(&self) -> StateLender<C> { self.lend }
}

/// Lend `state` through `lender` when the connection has both.
pub(crate) fn lend_state<C>(
    lender: Option<StateLender<C>>,
    state: Option<&C>,
) -> Option<LentState<'_>> {
    Some(lender?(state?))
}

/// Callback invoked when a connection is closed.
///
/// When an application registers this callback and a matching
/// [`ConnectionSetup`] has produced state, teardown runs exactly once after
/// the connection stops processing. That guarantee covers clean completion,
/// stream-processing errors such as malformed frames or failed sends, and a
/// handler panic caught by the connection runtime.
///
/// It also covers a connection the server closes itself, whether the close
/// was requested through a push handle, the session registry, a response that
/// closes after its reply, or a server stop with a drain deadline.
///
/// Teardown does not run when setup was absent, failed, or never completed, nor
/// when the connection future is dropped or aborted before processing stops.
/// A panic during setup or teardown is not retried. Builds using
/// `panic = "abort"` cannot recover a handler panic for finalization. See
/// [ADR-012](https://github.com/leynos/wireframe/blob/main/docs/adrs/adr-0012-prepared-application-templates-and-connection-local-runtimes.md)
/// for the full contract and its accepted gaps.
///
/// # Examples
///
/// ```rust,no_run
/// use wireframe::app::ConnectionTeardown;
/// let teardown: Box<ConnectionTeardown<String>> = Box::new(|state| {
///     Box::pin(async move {
///         println!("Dropping {state}");
///     })
/// });
/// ```
pub type ConnectionTeardown<C> =
    dyn Fn(C) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync;
