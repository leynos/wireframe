//! Integration coverage for connection preamble reading and hand-off.
//!
//! `basic` covers parsing, and `callbacks` covers the success and failure
//! callback contract. `carried` and `isolation` prove that an accepted
//! preamble reaches only its own connection's context, while `retention`
//! proves that failed, rejected, abandoned and handed-over handshakes keep
//! nothing. `responses` and `timeouts` cover the handler replies and the
//! timing boundaries. `support` holds the preamble types, frame builders, callback
//! holders and setup counters shared by those modules.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

#[path = "basic.rs"]
mod basic;
#[path = "callbacks.rs"]
mod callbacks;
#[path = "carried.rs"]
mod carried;
#[path = "handover.rs"]
mod handover;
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

mod typed_replay;
mod typed_responses;
mod typed_support;
mod typed_timeouts;
#[path = "view.rs"]
mod view;
