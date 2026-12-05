//! Tests for connection preamble reading.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

#[path = "basic.rs"]
mod basic;
#[path = "callbacks.rs"]
mod callbacks;
#[path = "carried.rs"]
mod carried;
#[path = "isolation.rs"]
mod isolation;
#[path = "responses.rs"]
mod responses;
#[path = "retention.rs"]
mod retention;
#[path = "support.rs"]
mod support;
#[path = "timeouts.rs"]
mod timeouts;
