//! Downstream feature-gate fixtures for the client pool's `test-support` API.
//!
//! The package exists to answer one question the workspace's own tests cannot:
//! do `ClientPool::pool_size` and `PooledClientLease::slot_id` disappear when
//! `test-support` is off? Trybuild forwards the harness features to its fixture
//! and the root manifest's `wireframe_testing` development dependency enables
//! `test-support`, so no trybuild case can observe the absent state. This
//! package depends on `wireframe` alone; see its `Cargo.toml` for the full
//! rationale.

#![forbid(unsafe_code)]

/// Compiles against the stable public pool API in every configuration.
pub mod public_api;
/// Compiles only when the `test-support` feature is enabled.
#[cfg(feature = "test-support")]
pub mod support_accessors;

/// Verifies the cancellation trace events record `reason` as a string.
#[cfg(test)]
mod cancellation_reason_field_type;

/// Verifies the copied-byte recorders are inert without their feature.
#[cfg(test)]
mod copied_byte_recorders;

/// Verifies the public preamble metric name survives without `metrics`.
#[cfg(test)]
mod preamble_rejection_metric_name;

/// Verifies the public native session metric name survives without `metrics`.
#[cfg(test)]
mod native_session_metric_name;

/// Verifies the public native close-grace metric name survives without `metrics`.
#[cfg(test)]
mod native_close_metric_name;
