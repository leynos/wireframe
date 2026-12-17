//! End-to-end tests for the per-connection inactivity deadline.
//!
//! Each test drives a real prepared connection on a paused clock and asserts
//! the exact virtual instant at which the deadline expired, what the peer
//! received, and that the connection ended as one normal completion.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

#[path = "common/fallible_assertions/check.rs"]
mod fallible_check;
#[path = "common/fallible_assertions/check_equal.rs"]
mod fallible_check_equal;
#[path = "common/inactivity_support.rs"]
mod inactivity_support;
#[path = "common/protocol_request.rs"]
mod protocol_request;
#[path = "common/server_harness.rs"]
mod server_harness;

#[path = "connection_inactivity/activity.rs"]
mod activity;
#[path = "connection_inactivity/buffered.rs"]
mod buffered;
#[path = "connection_inactivity/builder.rs"]
mod builder;
#[path = "connection_inactivity/close_precedence.rs"]
mod close_precedence;
#[path = "connection_inactivity/custom_hooks.rs"]
mod custom_hooks;
#[path = "connection_inactivity/decisions.rs"]
mod decisions;
#[cfg(feature = "metrics")]
#[path = "connection_inactivity/expiry_metrics.rs"]
mod expiry_metrics;
#[path = "connection_inactivity/streaming.rs"]
mod streaming;
#[path = "connection_inactivity/streaming_support.rs"]
mod streaming_support;
#[path = "connection_inactivity/tcp.rs"]
mod tcp;
