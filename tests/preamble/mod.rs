//! Tests for connection preamble reading.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

#[path = "basic.rs"]
mod basic;
#[path = "callbacks.rs"]
mod callbacks;
#[path = "handover.rs"]
mod handover;
#[path = "responses.rs"]
mod responses;
#[path = "support.rs"]
mod support;
#[path = "timeouts.rs"]
mod timeouts;
