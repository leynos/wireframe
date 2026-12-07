//! End-to-end coverage for `Response::with_follow_ups`.
//!
//! The wire order of a reply and the frames it causes must not depend on where
//! a handler's future happens to yield. [`ordering`] drives handlers that queue
//! a push and build identical output through a real server connection; one
//! suspends once after queuing and one returns at once, and their reply and
//! follow-up frames must match. It also repeats the comparison with a streamed
//! reply, whose terminator must precede the follow-ups.
//! [`gated_transport`] holds the transport after the reply prefix and queues a
//! push from another task, so a concurrent push can only reach the wire at a
//! frame boundary.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

// The recorder and harness are shared with the protocol hook test binaries, so
// this binary uses only the helpers its own scenarios need.
#[expect(
    dead_code,
    reason = "the shared recorder and harness also expose helpers used by other test binaries"
)]
#[path = "common/hook_recorder.rs"]
mod hook_recorder;

#[path = "server_follow_ups/gated_support.rs"]
mod gated_support;

#[path = "server_follow_ups/gated_transport.rs"]
mod gated_transport;

#[path = "server_follow_ups/streamed_interleave.rs"]
mod streamed_interleave;

#[path = "server_follow_ups/ordering.rs"]
mod ordering;

#[expect(
    dead_code,
    reason = "the shared recorder and harness also expose helpers used by other test binaries"
)]
#[path = "server_protocol_hooks/harness.rs"]
mod harness;

use harness::ROUTE;
use wireframe::{app::Envelope, response::Response};

/// Correlation identifier carried by the follow-ups this suite emits.
const OTHER_CORRELATION: u64 = 99;
/// Correlation identifier `build_request` sends with every request.
const REQUEST_CORRELATION: u64 = 7;
/// Reply payload the composed handlers return.
const REPLY_PAYLOAD: u8 = 9;
/// Payload of the first ordinary follow-up.
const FIRST_FOLLOW_UP: u8 = 1;
/// Payload of the second ordinary follow-up.
const SECOND_FOLLOW_UP: u8 = 2;
/// Payload the concurrent task pushes.
const CONCURRENT_PUSH: &[u8] = b"PUSH";
/// Transport buffer large enough for the gated reply and its follow-ups.
const GATED_BUFFER: usize = 64 * 1024;

/// The reply and follow-ups every ordering handler returns.
fn composed_response() -> Response<Envelope, ()> {
    Response::Single(Envelope::new(ROUTE, None, vec![REPLY_PAYLOAD])).with_follow_ups(vec![
        Envelope::new(ROUTE, Some(OTHER_CORRELATION), vec![FIRST_FOLLOW_UP]),
        Envelope::new(ROUTE, None, vec![SECOND_FOLLOW_UP]),
    ])
}
