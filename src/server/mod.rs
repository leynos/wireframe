//! Tokio-based server for [`WireframeApp`] instances.
//!
//! [`WireframeServer`] spawns worker tasks to accept TCP connections and can
//! decode an optional preamble before handing the stream to the application.

use core::marker::PhantomData;
use std::{
    io,
    sync::{Arc, Mutex},
    time::Duration,
};

use bincode::error::DecodeError;
use futures::future::BoxFuture;
use tokio::{net::TcpListener, sync::oneshot};

use crate::{
    app::{Envelope, Packet, WireframeApp},
    codec::FrameCodec,
    frame::FrameMetadata,
    message::{DecodeWith, EncodeWith},
    preamble::Preamble,
    serializer::Serializer,
};

/// Compute the default worker count from available CPU parallelism.
pub(crate) fn default_worker_count() -> usize {
    std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get)
}

/// Handler invoked when a connection preamble decodes successfully.
///
/// Implementors may perform asynchronous I/O on the provided stream before the
/// connection is handed off to [`WireframeApp`].
///
/// Returning an error rejects the connection: the error is logged, the stream
/// is closed, and the application never receives it. A handler can therefore
/// enforce pre-application access controls by writing any rejection response
/// and then returning the error.
///
/// # Examples
/// ```no_run
/// use std::io;
///
/// use futures::future::BoxFuture;
/// use tokio::net::TcpStream;
/// use wireframe::{app::WireframeApp, server::WireframeServer};
///
/// #[derive(bincode::Decode)]
/// struct MyPreamble;
///
/// let _server = WireframeServer::new(|| -> WireframeApp { WireframeApp::default() })
///     .with_preamble::<MyPreamble>()
///     .on_preamble_decode_success(
///         |_preamble: &MyPreamble, stream: &mut TcpStream| -> BoxFuture<'_, io::Result<()>> {
///             Box::pin(async move {
///                 // Perform any initial handshake here.
///                 Ok(())
///             })
///         },
///     );
/// ```
pub trait PreambleSuccessHandler<T>:
    for<'a> Fn(&'a T, &'a mut tokio::net::TcpStream) -> BoxFuture<'a, io::Result<()>>
    + Send
    + Sync
    + 'static
{
}

impl<T, F> PreambleSuccessHandler<T> for F where
    F: for<'a> Fn(&'a T, &'a mut tokio::net::TcpStream) -> BoxFuture<'a, io::Result<()>>
        + Send
        + Sync
        + 'static
{
}

/// [`PreambleSuccessHandler`] wrapped in `Arc`.
pub type PreambleHandler<T> = Arc<dyn PreambleSuccessHandler<T>>;

mod handover;
pub(crate) use handover::PreambleSuccessSlot;
pub use handover::{
    PreambleOutcome,
    PreambleOutcomeHandler,
    PreambleWriteView,
    RawConnectionHandoff,
    RawPhaseFuture,
    RawPhaseHandler,
    RawPhaseTeardown,
    RawPhaseTeardownFuture,
};

/// Handler invoked when decoding a connection preamble fails.
///
/// Implementors may perform asynchronous I/O on the provided stream to emit a
/// response before the connection is closed.
pub type PreambleFailure = Arc<
    dyn for<'a> Fn(&'a DecodeError, &'a mut tokio::net::TcpStream) -> BoxFuture<'a, io::Result<()>>
        + Send
        + Sync
        + 'static,
>;

/// Convert a factory output into a `Result` for a server application.
pub trait FactoryResult {
    /// Application type the factory produces.
    type App: ServerApplication;

    /// Error type returned when conversion fails.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Convert the value into a `Result`.
    ///
    /// # Errors
    ///
    /// Returns any error produced while converting into the result form.
    fn into_result(self) -> Result<Self::App, Self::Error>;
}

impl<Ser, Ctx, E, Codec> FactoryResult for WireframeApp<Ser, Ctx, E, Codec>
where
    Ser: Serializer + FrameMetadata<Frame = Envelope> + Send + Sync + 'static,
    Ctx: Send + 'static,
    E: Packet + 'static,
    Codec: FrameCodec,
    Envelope: DecodeWith<Ser> + EncodeWith<Ser>,
{
    type App = Self;
    type Error = std::convert::Infallible;

    fn into_result(self) -> Result<Self, Self::Error> { Ok(self) }
}

impl<Ser, Ctx, E, Codec, Err> FactoryResult for Result<WireframeApp<Ser, Ctx, E, Codec>, Err>
where
    Ser: Serializer + FrameMetadata<Frame = Envelope> + Send + Sync + 'static,
    Ctx: Send + 'static,
    E: Packet + 'static,
    Codec: FrameCodec,
    Envelope: DecodeWith<Ser> + EncodeWith<Ser>,
    Err: std::error::Error + Send + Sync + 'static,
{
    type App = WireframeApp<Ser, Ctx, E, Codec>;
    type Error = Err;

    fn into_result(self) -> Result<Self::App, Self::Error> { self }
}

/// Factory trait for building the server application.
///
/// The server evaluates this factory exactly once for each
/// [`WireframeServer::run_with_shutdown`] invocation. It then prepares that
/// application once and shares the resulting immutable connection service
/// across every accepted connection.
pub trait AppFactory: Send + Sync + Clone + 'static {
    /// Application type this factory builds.
    type App: ServerApplication;

    /// Error type returned when the factory cannot construct an application.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Build the application instance for one server run.
    ///
    /// # Errors
    ///
    /// Returns any error raised by the factory while constructing the app.
    fn build(&self) -> Result<Self::App, Self::Error>;
}

/// A factory that consumes one application supplied to
/// [`WireframeServer::from_app`].
///
/// This type is public only because Rust exposes the constructor's inferred
/// server type to downstream callers; construct it through `from_app`.
#[doc(hidden)]
pub struct PrebuiltAppFactory<Ser, Ctx, E, Codec>
where
    Ser: Serializer + FrameMetadata<Frame = Envelope> + Send + Sync + 'static,
    Ctx: Send + 'static,
    E: Packet + 'static,
    Codec: FrameCodec,
    Envelope: DecodeWith<Ser> + EncodeWith<Ser>,
{
    /// Application reserved for the sole startup evaluation of one server.
    app: PrebuiltAppSlot<Ser, Ctx, E, Codec>,
}

/// Shared slot retaining an application until the server evaluates its factory.
type PrebuiltAppSlot<Ser, Ctx, E, Codec> = Arc<Mutex<Option<WireframeApp<Ser, Ctx, E, Codec>>>>;

impl<Ser, Ctx, E, Codec> Clone for PrebuiltAppFactory<Ser, Ctx, E, Codec>
where
    Ser: Serializer + FrameMetadata<Frame = Envelope> + Send + Sync + 'static,
    Ctx: Send + 'static,
    E: Packet + 'static,
    Codec: FrameCodec,
    Envelope: DecodeWith<Ser> + EncodeWith<Ser>,
{
    fn clone(&self) -> Self {
        Self {
            app: Arc::clone(&self.app),
        }
    }
}

impl<Ser, Ctx, E, Codec> PrebuiltAppFactory<Ser, Ctx, E, Codec>
where
    Ser: Serializer + FrameMetadata<Frame = Envelope> + Send + Sync + 'static,
    Ctx: Send + 'static,
    E: Packet + 'static,
    Codec: FrameCodec,
    Envelope: DecodeWith<Ser> + EncodeWith<Ser>,
{
    /// Retain an application until the server starts.
    pub(crate) fn new(app: WireframeApp<Ser, Ctx, E, Codec>) -> Self {
        Self {
            app: Arc::new(Mutex::new(Some(app))),
        }
    }
}

impl<Ser, Ctx, E, Codec> AppFactory for PrebuiltAppFactory<Ser, Ctx, E, Codec>
where
    Ser: Serializer + FrameMetadata<Frame = Envelope> + Send + Sync + 'static,
    Ctx: Send + 'static,
    E: Packet + 'static,
    Codec: FrameCodec,
    Envelope: DecodeWith<Ser> + EncodeWith<Ser>,
{
    type App = WireframeApp<Ser, Ctx, E, Codec>;
    type Error = io::Error;

    fn build(&self) -> Result<Self::App, Self::Error> {
        let mut app = self
            .app
            .lock()
            .map_err(|_| io::Error::other("pre-built application factory lock poisoned"))?;
        app.take().ok_or_else(|| {
            io::Error::other("pre-built application was already consumed by a server run")
        })
    }
}

impl<F, R> AppFactory for F
where
    F: Fn() -> R + Send + Sync + Clone + 'static,
    R: FactoryResult,
{
    type App = R::App;
    type Error = R::Error;

    fn build(&self) -> Result<Self::App, Self::Error> { (self)().into_result() }
}

/// Tokio-based server for [`WireframeApp`] instances.
///
/// The server carries a typestate `S` indicating whether it is
/// [`Unbound`] (not yet bound to a TCP listener) or [`Bound`]. New
/// servers start `Unbound` and must call [`WireframeServer::bind`] or
/// [`WireframeServer::bind_existing_listener`] before running. The startup
/// factory is evaluated once, its app is prepared once, and one immutable
/// prepared root is shared by every worker and connection task. The server
/// listens for a shutdown signal using
/// `tokio::signal::ctrl_c` and notifies all workers to stop accepting new
/// connections.
///
/// # Examples
/// ```no_run
/// use wireframe::{
///     app::WireframeApp,
///     server::{ServerError, WireframeServer},
/// };
///
/// # #[tokio::main]
/// # async fn main() -> Result<(), ServerError> {
/// // Start unbound (S = Unbound)
/// let srv = WireframeServer::new(|| -> WireframeApp { WireframeApp::default() });
///
/// // Transition to bound (S = Bound)
/// let addr = std::net::SocketAddr::from(([127, 0, 0, 1], 0));
/// let srv = srv.bind(addr)?;
///
/// // Run the server
/// srv.run().await
/// # }
/// ```
pub struct WireframeServer<F, T = (), S = Unbound>
where
    F: AppFactory,
    // `Preamble` covers types implementing `BorrowDecode` for any lifetime,
    // enabling decoding of borrowed data without external context.
    // `()` satisfies this bound via bincode's `BorrowDecode` support for unit,
    // so servers default to having no preamble.
    T: Preamble,
    S: ServerState,
{
    /// Startup factory evaluated once for each server run.
    pub(crate) factory: F,
    /// Number of accept-loop worker tasks to supervise.
    pub(crate) workers: usize,
    /// Optional callback run after a valid preamble.
    pub(crate) on_preamble_success: Option<PreambleSuccessSlot<T>>,
    /// Optional callback run when preamble validation fails.
    pub(crate) on_preamble_failure: Option<PreambleFailure>,
    /// Optional decoder paired with its typed rejection handler.
    pub(in crate::server) preamble_strategy:
        Option<Arc<dyn preamble_strategy::PreambleStrategy<T>>>,
    /// Channel used to notify when the server is ready.
    ///
    /// # Thread Safety
    /// This sender is `Send` and may be moved between threads safely.
    ///
    /// # Single-use Semantics
    /// A `oneshot::Sender` can transmit only one readiness notification. After
    /// sending, the sender is consumed and cannot be reused.
    ///
    /// # Implications
    /// Because only one notification may be sent, a new `ready_tx` must be
    /// provided each time the server is started.
    pub(crate) ready_tx: Option<oneshot::Sender<()>>,
    /// Retry policy used when accepting a connection fails transiently.
    pub(crate) backoff_config: BackoffConfig,
    /// Maximum duration allowed for reading a preamble before timing out.
    ///
    /// Defaults to [`DEFAULT_PREAMBLE_TIMEOUT`] (10 s). `None` disables the
    /// bound and is only reachable through
    /// [`WireframeServer::disable_preamble_timeout`]. A zero or sub-millisecond
    /// timeout is normalized to 1 ms when configured.
    pub(crate) preamble_timeout: Option<Duration>,
    /// Typestate tracking whether the server has been bound to a listener.
    /// [`Unbound`] servers require binding before they can run.
    pub(crate) state: S,
    /// Typestate marker retaining the preamble type.
    pub(crate) _preamble: PhantomData<T>,
}

/// Marker indicating the server has not yet bound a listener.
#[derive(Debug, Clone, Copy, Default)]
pub struct Unbound;

/// Marker indicating the server is bound to a TCP listener.
#[derive(Debug, Clone)]
pub struct Bound {
    /// Shared non-blocking listener used by all supervised workers.
    pub(crate) listener: Arc<TcpListener>,
}

/// Trait implemented by [`Unbound`] and [`Bound`] to model binding typestate.
pub trait ServerState: sealed::Sealed {}

mod sealed {
    //! Prevent external implementations of [`ServerState`].

    /// Private supertrait prevents external typestate implementations.
    pub trait Sealed {}
    impl Sealed for super::Unbound {}
    impl Sealed for super::Bound {}
}

impl ServerState for Unbound {}

impl ServerState for Bound {}

pub(crate) mod application;
mod config;
/// Default deadline applied to the connection preamble read.
pub use config::preamble::DEFAULT_PREAMBLE_TIMEOUT;
pub use config::{binding, preamble};
pub(crate) mod connection_service;
pub use application::ServerApplication;
pub use connection_service::{ConnectionService, ConnectionServiceContext};
mod connection_spawner;
mod preamble_strategy;
pub use preamble_strategy::PreambleRejectionHandler;

pub mod error;
pub use error::ServerError;
mod runtime;

mod shutdown;
/// Re-exported configuration types for server backoff behaviour.
pub use runtime::BackoffConfig;
pub use shutdown::ServerShutdown;
pub(in crate::server) use shutdown::ServerTerminal;

#[cfg(test)]
pub(crate) mod test_util;
