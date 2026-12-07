//! End-to-end TCP coverage for the connection view lent to handlers.
//!
//! Every scenario drives a real [`WireframeServer`] over a socket, so the
//! tests cover the path a deployed server takes: accept, publish, set up,
//! dispatch, and tear down. One prepared application serves every connection,
//! which is what makes per-connection state observable only through the
//! [`ConnectionView`]: nothing a route closure captures can differ between
//! two connections.
//!
//! - [`isolation`] proves two concurrent connections observe different state, identifiers, and peer
//!   addresses in the same handlers, across `route`, `route_response`, `streaming_route`, and
//!   `wrap`.
//! - [`lifecycle`] proves setup observes the connection's identity and published push handle, and
//!   that teardown receives each connection's value by value, exactly once.
//! - [`setup_close`] proves a close requested while setup is still pending ends the connection.
//! - [`setup_push`] proves a setup callback that pushes past its own full queue is told so at once,
//!   and that the connection then starts, delivers what was accepted, and tears down.
//!
//! [`WireframeServer`]: wireframe::server::WireframeServer
//! [`ConnectionView`]: wireframe::app::ConnectionView

#![forbid(unsafe_code)]

mod isolation;
mod lifecycle;
mod setup_close;
mod setup_push;
mod support;
