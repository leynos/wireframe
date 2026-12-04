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
//!
//! [`WireframeServer`]: wireframe::server::WireframeServer
//! [`ConnectionView`]: wireframe::app::ConnectionView

#![forbid(unsafe_code)]

mod isolation;
mod lifecycle;
mod support;
