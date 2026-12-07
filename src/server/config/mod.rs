//! Configuration utilities for [`WireframeServer`].
//!
//! Provides a fluent builder for configuring server instances. Worker counts,
//! ready-signal channels and optional callbacks are set here. TCP binding lives
//! in the [`binding`] module; preamble behaviour is customized
//! via [`preamble`]. Servers start [`Unbound`](super::Unbound)
//! and must call [`bind`](super::WireframeServer::bind) or
//! [`bind_existing_listener`](super::WireframeServer::bind_existing_listener)
//! before running. The `run` methods are available only once the server is
//! [`Bound`](super::Bound).

use core::marker::PhantomData;

use tokio::sync::oneshot;

use super::{AppFactory, BackoffConfig, PrebuiltAppFactory, ServerState, Unbound, WireframeServer};
use crate::{
    app::{Packet, WireframeApp},
    codec::FrameCodec,
    preamble::Preamble,
    serializer::Serializer,
};

/// Generate a consuming setter that preserves builder typestate.
macro_rules! builder_setter {
    ($(#[$meta:meta])* $fn:ident, $field:ident, $arg:ident: $ty:ty => $assign:expr) => {
        $(#[$meta])*
        #[must_use]
        pub fn $fn(mut self, $arg: $ty) -> Self {
            self.$field = $assign;
            self
        }
    };
}

/// Generate a callback setter that stores handlers behind shared ownership.
macro_rules! builder_callback {
    ($(#[$meta:meta])* $fn:ident, $field:ident, $($bound:tt)*) => {
        $(#[$meta])*
        #[must_use]
        pub fn $fn<H>(mut self, handler: H) -> Self
        where
            H: $($bound)*,
        {
            self.$field = Some(std::sync::Arc::new(handler));
            self
        }
    };
}

pub mod binding;
pub mod preamble;

/// Delegate worker-count selection to the server-wide CPU fallback policy.
fn default_worker_count() -> usize { super::default_worker_count() }
#[cfg(test)]
mod tests;

impl<F, Ser, Ctx, E, Codec> WireframeServer<F, (), Unbound, Ser, Ctx, E, Codec>
where
    F: AppFactory<Ser, Ctx, E, Codec>,
    Ser: Serializer + Send + Sync + 'static,
    Ctx: Send + 'static,
    E: Packet,
    Codec: FrameCodec,
{
    /// Create a new `WireframeServer` from the given application factory.
    ///
    /// The factory is evaluated once at the beginning of each server run. Its
    /// application is prepared once and then shared immutably by every
    /// connection. Use [`WireframeServer::from_app`] when the application has
    /// already been built.
    ///
    /// The worker count defaults to the number of available CPU cores (or 1 if
    /// this cannot be determined). The preamble read is bounded by
    /// [`preamble::DEFAULT_PREAMBLE_TIMEOUT`] unless
    /// [`preamble_timeout`](WireframeServer::preamble_timeout) or
    /// [`disable_preamble_timeout`](WireframeServer::disable_preamble_timeout)
    /// overrides it. The server is initially [`Unbound`]; call
    /// [`bind`](WireframeServer::bind) or
    /// [`bind_existing_listener`](WireframeServer::bind_existing_listener)
    /// (methods provided by the [`binding`] module) before running the server.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::{app::WireframeApp, server::WireframeServer};
    ///
    /// let server = WireframeServer::new(|| -> WireframeApp { WireframeApp::default() });
    /// assert!(server.worker_count() >= 1);
    /// ```
    #[must_use]
    pub fn new(factory: F) -> Self {
        let workers = default_worker_count();
        Self {
            factory,
            workers,
            on_preamble_success: None,
            on_preamble_failure: None,
            preamble_strategy: None,
            ready_tx: None,
            backoff_config: BackoffConfig::default(),
            preamble_timeout: Some(preamble::DEFAULT_PREAMBLE_TIMEOUT),
            state: Unbound,
            _app: PhantomData,
            _preamble: PhantomData,
        }
    }
}

impl<Ser, Ctx, E, Codec>
    WireframeServer<PrebuiltAppFactory<Ser, Ctx, E, Codec>, (), Unbound, Ser, Ctx, E, Codec>
where
    Ser: Serializer + Send + Sync + 'static,
    Ctx: Send + 'static,
    E: Packet,
    Codec: FrameCodec,
{
    /// Create an unbound server from an already-built application.
    ///
    /// The supplied application is prepared once when the server starts, then
    /// shared immutably by all connection tasks. Use lifecycle setup state `C`
    /// through [`WireframeApp::on_connection_setup`] for connection-specific
    /// state.
    #[must_use]
    pub fn from_app(app: WireframeApp<Ser, Ctx, E, Codec>) -> Self {
        Self::new(PrebuiltAppFactory::new(app))
    }
}

impl<F, T, S, Ser, Ctx, E, Codec> WireframeServer<F, T, S, Ser, Ctx, E, Codec>
where
    F: AppFactory<Ser, Ctx, E, Codec>,
    T: Preamble,
    S: ServerState,
    Ser: Serializer + Send + Sync,
    Ctx: Send + 'static,
    E: Packet,
    Codec: FrameCodec,
{
    builder_setter!(
        /// Set the number of worker tasks to spawn for the server.
        ///
        /// A minimum of one worker is enforced.
        ///
        /// # Examples
        ///
        /// ```
        /// use wireframe::{app::WireframeApp, server::WireframeServer};
        ///
        /// let server = WireframeServer::new(|| -> WireframeApp { WireframeApp::default() }).workers(4);
        /// assert_eq!(server.worker_count(), 4);
        ///
        /// let server = WireframeServer::new(|| -> WireframeApp { WireframeApp::default() }).workers(0);
        /// assert_eq!(server.worker_count(), 1);
        /// ```
        workers, workers, count: usize => count.max(1)
    );

    builder_setter!(
        /// Configure a channel used to signal when the server is ready to accept connections.
        ///
        /// # Examples
        ///
        /// ```
        /// use tokio::sync::oneshot;
        /// use wireframe::{app::WireframeApp, server::WireframeServer};
        ///
        /// let (tx, _rx) = oneshot::channel();
        /// let server =
        ///     WireframeServer::new(|| -> WireframeApp { WireframeApp::default() }).ready_signal(tx);
        /// ```
        ready_signal, ready_tx, tx: oneshot::Sender<()> => Some(tx)
    );

    builder_setter!(
        /// Configure accept-loop backoff behaviour.
        ///
        /// The supplied configuration is passed to
        /// [`BackoffConfig::normalized`] (`cfg.normalized()`) before being
        /// stored. Normalization clamps `initial_delay` to at least 1 ms and no
        /// greater than `max_delay`. If `initial_delay` exceeds `max_delay`,
        /// the values are swapped. Normalization applies any other adjustments
        /// `BackoffConfig::normalized` defines so out-of-range values are
        /// corrected rather than preserved.
        ///
        /// Invariants:
        /// - `initial_delay` must be >= 1 ms
        /// - `initial_delay` must be <= `max_delay`
        accept_backoff, backoff_config, cfg: BackoffConfig => cfg.normalized()
    );

    /// Returns the configured number of worker tasks for the server.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::{app::WireframeApp, server::WireframeServer};
    ///
    /// let server = WireframeServer::new(|| -> WireframeApp { WireframeApp::default() }).workers(8);
    /// assert_eq!(server.worker_count(), 8);
    /// ```
    #[inline]
    #[must_use]
    pub const fn worker_count(&self) -> usize { self.workers }
}
