//! Tests for connection preamble reading.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

#[path = "basic.rs"]
mod basic;
#[path = "callbacks.rs"]
mod callbacks;
#[path = "responses.rs"]
mod responses;
#[path = "support.rs"]
mod support;
#[path = "timeouts.rs"]
mod timeouts;

mod typed_replay;
mod typed_responses;
mod typed_support;
mod typed_timeouts;
