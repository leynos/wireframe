//! Behavioural tests for the serial native adapter driver.
//!
//! Each module drives a prepared native application over in-memory duplex
//! streams or real loopback sockets and observes the adapter, handler and
//! shell through a shared recorder.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

#[cfg(feature = "metrics")]
mod close_observability;
mod error_classes;
mod hosting;
mod limits;
mod ordering;
mod peer_log_safety;
mod settlement_faults;
mod shutdown;
mod support;
#[cfg(feature = "metrics")]
mod termination_observability;
