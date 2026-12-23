//! Integration tests for connection actor queue helpers and multi-packet handling.
//!
//! Scenarios are grouped by concern under the `connection/` module directory:
//! - Shared counters, harness configuration, and assertions (`support.rs`)
//! - Multi-packet forwarding, closed handling, and drains (`multi_packet.rs`)
//! - Closure-reason logging (`logs.rs`)
//! - Response completion without post-completion polling (`response_completion.rs`)
//! - Queue polling and lifecycle state (`state.rs`)
#![cfg(not(loom))]
#![forbid(unsafe_code)]

#[path = "logs.rs"]
mod logs;
#[path = "multi_packet.rs"]
mod multi_packet;
#[path = "response_completion.rs"]
mod response_completion;
#[path = "state.rs"]
mod state;
#[path = "support.rs"]
mod support;
