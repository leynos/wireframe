//! TCP integration tests for client fragmentation and message assembly.
//!
//! The tests run over real loopback sockets. The pair tests use a real
//! `WireframeApp` with `enable_fragmentation`, so both the request and the
//! reply cross the server's own fragment wire format. The protocol tests use a
//! scripted server that writes the test protocol's first and continuation
//! frames, exercising the client's `MessageAssembler` path and its bounds.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

mod pair;
mod protocol;
mod support;

mod pair_cleanup_tests;
#[path = "../common/pair_scenario.rs"]
mod pair_scenario;
