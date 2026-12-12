//! End-to-end coverage for the connection view lent to handlers.
//!
//! [`isolation`] and [`lifecycle`] drive a real [`WireframeServer`] over TCP,
//! so they cover the path a deployed server takes: accept, publish, set up,
//! dispatch, and tear down. One prepared application serves every connection,
//! which is what makes per-connection state observable only through the
//! [`ConnectionView`]: nothing a route closure captures can differ between
//! two connections.
//!
//! [`setup_close`] and [`setup_push`] drive
//! [`PreparedApp::handle_connection_result`] over an in-memory duplex stream
//! instead. They test what happens while setup runs, which involves no accept
//! path, and a duplex stream lets each test hold the connection task and
//! observe exactly when it ends.
//!
//! - [`isolation`] proves two concurrent connections observe different state, identifiers, and peer
//!   addresses in the same handlers, across `route`, `route_response`, `streaming_route`, the
//!   fallback, and `wrap`.
//! - [`lifecycle`] proves setup observes the connection's identity and published push handle, and
//!   that teardown receives each connection's value by value, exactly once.
//! - [`setup_close`] proves a close requested while setup is still pending ends the connection.
//! - [`setup_push`] proves a setup callback that pushes past its own full queue is told so at once,
//!   and that the connection then starts, delivers what was accepted, and tears down.
//! - [`parked`] proves a message parked behind a live streaming body still reads the connection it
//!   arrived on, through both the streaming and buffered parked paths.
//!
//! [`WireframeServer`]: wireframe::server::WireframeServer
//! [`PreparedApp::handle_connection_result`]: wireframe::app::PreparedApp::handle_connection_result
//! [`ConnectionView`]: wireframe::app::ConnectionView

#![forbid(unsafe_code)]

mod client;
mod isolation;
mod lifecycle;
mod parked;
mod setup_close;
mod setup_push;
mod support;
