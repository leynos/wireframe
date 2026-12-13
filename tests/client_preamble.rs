//! Integration tests for the client preamble exchange and its deadlines.

#![cfg(not(loom))]
#![forbid(unsafe_code)]

#[path = "client_preamble/basic.rs"]
mod basic;
#[path = "client_preamble/greetings.rs"]
mod greetings;
#[path = "client_preamble/rejection.rs"]
mod rejection;
#[path = "client_preamble/support.rs"]
mod support;
#[path = "client_preamble/timeouts.rs"]
mod timeouts;
