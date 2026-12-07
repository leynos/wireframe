//! The alpha2 connection lifecycle composition regression (issue #931).
//!
//! A real server and socket exercise a graceful close request and an
//! inactivity deadline at the same lifecycle boundary, while a reply is held
//! in flight and pushes are already queued on the same connection.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

#[path = "common/fallible_assertions/check_equal.rs"]
mod fallible_check_equal;
#[path = "common/protocol_request.rs"]
mod protocol_request;
#[expect(
    dead_code,
    reason = "the shared server harness also exposes helpers other test binaries use"
)]
#[path = "common/server_harness.rs"]
mod server_harness;

#[path = "connection_lifecycle/graceful_close_wins.rs"]
mod graceful_close_wins;
#[path = "connection_lifecycle/harness.rs"]
mod harness;
