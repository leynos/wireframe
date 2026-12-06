//! Protocol-agnostic server lifecycle harness.
//!
//! [`spawn_wireframe_server`] accepts a fully configured but unbound
//! [`WireframeServer`](wireframe::server::WireframeServer), binds a reserved
//! loopback listener, waits for readiness, and returns a
//! [`RunningWireframeServer`]. The handle is not generic over the server's
//! application or protocol types, knows its address, and stops idempotently,
//! so a downstream crate can exercise its own serializer, codec, preamble, and
//! worker count without hand-rolling listener ownership.
//!
//! [`spawn_wireframe_server_and_connect`] composes the same lifecycle with one
//! caller-supplied asynchronous connector: it starts the server, passes the
//! ready address to the connector once, and returns the handle with the
//! connector's client. A failed connector stops the server and awaits its
//! drain, under the configured shutdown timeout (five seconds by default),
//! before the helper resolves.
//!
//! The helpers take over the readiness signal: the harness must know when
//! connection attempts are safe. `ready_signal` cannot be enforced, and the
//! server exposes no accessor that would reveal a caller-set sender, so a
//! sender installed before the call never fires. Do not configure
//! `ready_signal` on a server you pass here.
//!
//! # Examples
//!
//! ```rust
//! use wireframe::{app::WireframeApp, server::WireframeServer};
//! use wireframe_testing::{TestResult, spawn_wireframe_server};
//!
//! #[tokio::main(flavor = "current_thread")]
//! async fn main() -> TestResult<()> {
//!     let mut server = spawn_wireframe_server(WireframeServer::new(|| -> WireframeApp {
//!         WireframeApp::default()
//!     }))
//!     .await?;
//!
//!     assert!(server.local_addr().ip().is_loopback());
//!     server.shutdown().await?;
//!     Ok(())
//! }
//! ```

mod connector;
mod handle;
mod lifecycle;
mod options;
mod outcome;

pub use self::{
    connector::spawn_wireframe_server_and_connect,
    handle::RunningWireframeServer,
    lifecycle::{
        spawn_wireframe_server,
        spawn_wireframe_server_on,
        spawn_wireframe_server_with_options,
    },
    options::ServerHarnessOptions,
    outcome::ShutdownOutcome,
};
pub(crate) use self::{
    connector::{ConnectFailure, connect_ready},
    lifecycle::{bind_with_readiness, start_bound},
};
