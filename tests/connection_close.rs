//! End-to-end coverage for server-initiated connection close.
//!
//! Each scenario runs a real server over TCP and asserts what the peer
//! observes: the frames it reads, then the end of the stream. The scenarios
//! are grouped by who asks for the close:
//!
//! - `handler` — the handler that is answering the connection;
//! - `external` — another task holding only an identifier or a push handle;
//! - `drain` — a server stop with a drain deadline.
//!
//! What a requested close logs and counts is asserted in
//! `connection_close_observability.rs`, which needs a process to itself.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

#[path = "common/connection_close_support.rs"]
mod support;

#[path = "common/stalled_peer.rs"]
mod stalled_peer;

#[cfg(feature = "metrics")]
#[path = "connection_close/counters.rs"]
mod counters;
#[path = "connection_close/drain.rs"]
mod drain;
#[path = "connection_close/external.rs"]
mod external;
#[path = "connection_close/handler.rs"]
mod handler;

use std::sync::Arc;

use tokio::sync::Notify;
use wireframe::{
    app::{Envelope, ResponseHandler},
    close::CloseMode,
    correlation::CorrelatableFrame,
    response::Response,
};

/// Route whose handler replies and then closes its own connection.
const FAREWELL_ROUTE: u32 = 7;
/// Route whose handler never returns.
const STALLED_ROUTE: u32 = 8;
/// Reply payload written before a handler-requested close.
const FAREWELL: &[u8] = b"farewell";

/// Build a handler that replies with [`FAREWELL`] and closes with `mode`.
fn farewell_handler(mode: CloseMode) -> ResponseHandler<Envelope> {
    Arc::new(move |request: &Envelope, _| {
        let correlation = request.correlation_id();
        Box::pin(async move {
            Response::Single(Envelope::new(
                FAREWELL_ROUTE,
                correlation,
                FAREWELL.to_vec(),
            ))
            .close_after(mode)
        })
    })
}

/// Build a handler that signals `entered` and then never returns.
fn stalled_handler(entered: Arc<Notify>) -> ResponseHandler<Envelope> {
    Arc::new(move |_request: &Envelope, _| {
        let started = Arc::clone(&entered);
        Box::pin(async move {
            started.notify_one();
            std::future::pending::<Response<Envelope, ()>>().await
        })
    })
}
