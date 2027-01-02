//! Native application builder and its limits.
//!
//! [`NativeApp`] pairs an adapter, a framing value and a handler with optional
//! connection setup and teardown hooks. Cloning the builder shares the
//! adapter, framing and handler so a server factory can return a fresh clone
//! for each run.

use std::{future::Future, num::NonZeroUsize, sync::Arc, time::Duration};

use super::{
    NativeAdapter,
    NativeFraming,
    NativeHandler,
    error::NativeConfigError,
    pending::{DEFAULT_MAX_PENDING_OPERATIONS, PENDING_CAPACITY},
    ticket::{GenerationSource, next_generation},
};
use crate::app::{ConnectionSetup, ConnectionTeardown, SetupHook};
#[cfg(not(loom))]
use crate::server::FactoryResult;

/// Default per-frame action limit.
const DEFAULT_ACTION_LIMIT: usize = 16;
/// Default grace granted to shut down the write half on a graceful close.
const DEFAULT_CLOSE_GRACE: Duration = Duration::from_secs(5);

/// Configurable limits for one native application.
#[derive(Clone, Copy, Debug)]
pub struct NativeLimits {
    /// Maximum actions accepted for one inbound frame.
    max_actions_per_frame: NonZeroUsize,
    /// Maximum pending operations outstanding on one connection.
    max_pending_operations: NonZeroUsize,
    /// Grace granted to shut down the write half on a graceful close.
    close_grace: Duration,
}

impl NativeLimits {
    /// Build limits from non-zero action and pending-operation caps.
    ///
    /// # Errors
    ///
    /// Returns [`NativeConfigError::PendingLimitTooLarge`] when the pending
    /// limit exceeds the supported pending capacity.
    pub const fn new(
        max_actions_per_frame: NonZeroUsize,
        max_pending_operations: NonZeroUsize,
    ) -> Result<Self, NativeConfigError> {
        if max_pending_operations.get() > PENDING_CAPACITY {
            return Err(NativeConfigError::PendingLimitTooLarge {
                limit: max_pending_operations.get(),
                maximum: PENDING_CAPACITY,
            });
        }
        Ok(Self {
            max_actions_per_frame,
            max_pending_operations,
            close_grace: DEFAULT_CLOSE_GRACE,
        })
    }

    /// Set the grace granted to shut down the write half on a graceful close.
    #[must_use]
    pub const fn with_close_grace(mut self, close_grace: Duration) -> Self {
        self.close_grace = close_grace;
        self
    }

    /// Maximum actions accepted for one inbound frame.
    #[must_use]
    pub const fn max_actions_per_frame(&self) -> usize { self.max_actions_per_frame.get() }

    /// Maximum pending operations outstanding on one connection.
    #[must_use]
    pub const fn max_pending_operations(&self) -> usize { self.max_pending_operations.get() }

    /// Grace granted to shut down the write half on a graceful close.
    #[must_use]
    pub const fn close_grace(&self) -> Duration { self.close_grace }
}

impl Default for NativeLimits {
    fn default() -> Self {
        const ACTIONS: Option<NonZeroUsize> = NonZeroUsize::new(DEFAULT_ACTION_LIMIT);
        const PENDING: Option<NonZeroUsize> = NonZeroUsize::new(DEFAULT_MAX_PENDING_OPERATIONS);
        Self {
            max_actions_per_frame: ACTIONS.unwrap_or(NonZeroUsize::MIN),
            max_pending_operations: PENDING.unwrap_or(NonZeroUsize::MIN),
            close_grace: DEFAULT_CLOSE_GRACE,
        }
    }
}

/// Shared parts extracted from a [`NativeApp`] for one prepared application.
type NativeAppParts<A, Fr, H, C> = (
    Arc<A>,
    Arc<Fr>,
    Arc<H>,
    Option<Arc<SetupHook<C>>>,
    Option<Arc<ConnectionTeardown<C>>>,
    NativeLimits,
    GenerationSource,
);

/// Builder pairing one native adapter, framing and handler.
pub struct NativeApp<A, Fr, H, C = ()>
where
    A: NativeAdapter,
    Fr: NativeFraming<Inbound = A::Inbound, Outbound = A::Outbound>,
    H: NativeHandler<A>,
{
    /// Protocol adapter shared across connections.
    adapter: Arc<A>,
    /// Framing factory shared across connections.
    framing: Arc<Fr>,
    /// Application handler shared across connections.
    handler: Arc<H>,
    /// Optional setup hook producing the lent connection state.
    setup: Option<Arc<SetupHook<C>>>,
    /// Optional teardown hook consuming that state at most once.
    teardown: Option<Arc<ConnectionTeardown<C>>>,
    /// Driver limits applied to every connection.
    limits: NativeLimits,
    /// Source of ledger generations for each connection's pending table.
    generation_source: GenerationSource,
}

impl<A, Fr, H, C> Clone for NativeApp<A, Fr, H, C>
where
    A: NativeAdapter,
    Fr: NativeFraming<Inbound = A::Inbound, Outbound = A::Outbound>,
    H: NativeHandler<A>,
{
    fn clone(&self) -> Self {
        Self {
            adapter: Arc::clone(&self.adapter),
            framing: Arc::clone(&self.framing),
            handler: Arc::clone(&self.handler),
            setup: self.setup.clone(),
            teardown: self.teardown.clone(),
            limits: self.limits,
            generation_source: self.generation_source,
        }
    }
}

impl<A, Fr, H> NativeApp<A, Fr, H, ()>
where
    A: NativeAdapter,
    Fr: NativeFraming<Inbound = A::Inbound, Outbound = A::Outbound>,
    H: NativeHandler<A>,
{
    /// Create a builder with default limits and no lifecycle hooks.
    #[must_use]
    pub fn new(adapter: A, framing: Fr, handler: H) -> Self {
        Self {
            adapter: Arc::new(adapter),
            framing: Arc::new(framing),
            handler: Arc::new(handler),
            setup: None,
            teardown: None,
            limits: NativeLimits::default(),
            generation_source: next_generation,
        }
    }
}

impl<A, Fr, H, C> NativeApp<A, Fr, H, C>
where
    A: NativeAdapter,
    Fr: NativeFraming<Inbound = A::Inbound, Outbound = A::Outbound>,
    H: NativeHandler<A>,
{
    /// Replace the driver limits applied to every connection.
    #[must_use]
    pub const fn with_limits(mut self, limits: NativeLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Replace the ledger generation source used for each connection.
    ///
    /// This is a `doc(hidden)` test-support seam: it lets a harness inject an
    /// exhausted source and exercise the fail-closed path deterministically.
    /// Production connections use the process-wide counter.
    #[cfg(all(any(test, feature = "test-support"), not(loom)))]
    #[doc(hidden)]
    #[must_use]
    pub const fn with_generation_source(mut self, source: fn() -> Option<u64>) -> Self {
        self.generation_source = source;
        self
    }

    /// Register a hook that builds the connection's lent state.
    ///
    /// The value is lent through [`ConnectionView::state`](crate::app::ConnectionView::state)
    /// to the adapter's `open` and to every handler invocation, then handed by
    /// value to teardown.
    ///
    /// # Errors
    ///
    /// This function currently always succeeds; it returns a `Result` for
    /// consistency with the envelope builder.
    pub fn on_connection_setup<SetupFn, Fut, C2>(
        self,
        setup: SetupFn,
    ) -> Result<NativeApp<A, Fr, H, C2>, NativeConfigError>
    where
        SetupFn: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = C2> + Send + 'static,
        C2: Send + Sync + 'static,
    {
        let callback: Box<ConnectionSetup<C2>> = Box::new(move |_connection| Box::pin(setup()));
        let hook = SetupHook::new(callback);
        Ok(NativeApp {
            adapter: self.adapter,
            framing: self.framing,
            handler: self.handler,
            setup: Some(Arc::new(hook)),
            teardown: None,
            limits: self.limits,
            generation_source: self.generation_source,
        })
    }

    /// Register a teardown hook that runs at most once after processing stops.
    ///
    /// # Errors
    ///
    /// This function currently always succeeds; it returns a `Result` for
    /// consistency with the envelope builder.
    pub fn on_connection_teardown<TeardownFn, Fut>(
        mut self,
        teardown: TeardownFn,
    ) -> Result<Self, NativeConfigError>
    where
        TeardownFn: Fn(C) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let callback: Box<ConnectionTeardown<C>> = Box::new(move |state| Box::pin(teardown(state)));
        self.teardown = Some(Arc::from(callback));
        Ok(self)
    }
}

impl<A, Fr, H, C> NativeApp<A, Fr, H, C>
where
    A: NativeAdapter,
    Fr: NativeFraming<Inbound = A::Inbound, Outbound = A::Outbound>,
    H: NativeHandler<A>,
    C: Send + 'static,
{
    /// Prepare the application once for a server run or direct connection use.
    ///
    /// # Errors
    ///
    /// Native preparation currently cannot fail; the result type matches
    /// [`WireframeApp::prepare`](crate::app::WireframeApp::prepare).
    pub fn prepare(
        self,
    ) -> impl Future<
        Output = Result<super::prepared::PreparedNativeApp<A, Fr, H, C>, crate::app::PrepareError>,
    > {
        std::future::ready(Ok(super::prepared::PreparedNativeApp::from_app(self)))
    }

    /// Decompose the builder into parts shared by every prepared connection.
    pub(crate) fn into_parts(self) -> NativeAppParts<A, Fr, H, C> {
        (
            self.adapter,
            self.framing,
            self.handler,
            self.setup,
            self.teardown,
            self.limits,
            self.generation_source,
        )
    }
}

#[cfg(not(loom))]
impl<A, Fr, H, C> FactoryResult for NativeApp<A, Fr, H, C>
where
    A: NativeAdapter,
    Fr: NativeFraming<Inbound = A::Inbound, Outbound = A::Outbound>,
    H: NativeHandler<A>,
    C: Send + Sync + 'static,
{
    type App = Self;
    type Error = std::convert::Infallible;

    fn into_result(self) -> Result<Self, Self::Error> { Ok(self) }
}
