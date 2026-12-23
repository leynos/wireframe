//! Metrics for multiplexed client sessions.
//!
//! Every metric uses a fixed label vocabulary, so protocol keys and adapter
//! state cannot create new series.

#[cfg(feature = "metrics")]
use std::sync::{Mutex, PoisonError};

#[cfg(feature = "metrics")]
use metrics::{counter, gauge};

/// Process-wide retained-entry total across multiplexed sessions.
///
/// The gauge is shared by every session in the process. The mutex makes the
/// total and its gauge update atomic, so concurrent sessions cannot publish an
/// older total over a newer one.
#[cfg(feature = "metrics")]
static PENDING_TOTAL: Mutex<usize> = Mutex::new(0);

/// Gauge of requests retained by every multiplexed session in the process,
/// abandoned keys included.
///
/// The gauge is process-wide; use
/// [`MultiplexHandle::pending_count`](crate::client::MultiplexHandle::pending_count)
/// and [`MultiplexHandle::pending_limit`](crate::client::MultiplexHandle::pending_limit)
/// for one session's occupancy.
///
/// ```plaintext
/// # HELP wireframe_multiplex_pending_requests Requests retained by all multiplexed sessions.
/// # TYPE wireframe_multiplex_pending_requests gauge
/// wireframe_multiplex_pending_requests 3
/// ```
pub const MULTIPLEX_PENDING: &str = "wireframe_multiplex_pending_requests";

/// Counter of inbound frames that matched no waiter.
///
/// ```plaintext
/// # HELP wireframe_multiplex_unmatched_frames_total Inbound frames discarded as unmatched.
/// # TYPE wireframe_multiplex_unmatched_frames_total counter
/// wireframe_multiplex_unmatched_frames_total 2
/// ```
pub const MULTIPLEX_UNMATCHED_FRAMES: &str = "wireframe_multiplex_unmatched_frames_total";

/// Counter of settled waiters, labelled by `published`.
pub const MULTIPLEX_SETTLEMENTS: &str = "wireframe_multiplex_settlements_total";

/// Counter of admission rejections, labelled by `reason`.
///
/// `reason` is one of `"closed"`, `"duplicate"`, or `"limit"`.
pub const MULTIPLEX_REJECTIONS: &str = "wireframe_multiplex_rejections_total";

/// Counter of multiplexed session terminations, labelled by `reason`.
///
/// `reason` is one of `"peer_eof"`, `"closed"`, `"handles_dropped"`,
/// `"read_error"`, `"write_error"`, or `"driver_dropped"`.
pub const MULTIPLEX_SESSION_TERMINATIONS: &str = "wireframe_multiplex_session_terminations_total";

/// Record the current retained-entry count.
#[cfg(feature = "metrics")]
pub(crate) fn set_pending(count: usize) {
    let value = f64::from(u32::try_from(count).unwrap_or(u32::MAX));
    gauge!(MULTIPLEX_PENDING).set(value);
}

/// Record one retained entry across all sessions.
#[cfg(feature = "metrics")]
pub(crate) fn pending_added() {
    let mut total = PENDING_TOTAL.lock().unwrap_or_else(PoisonError::into_inner);
    *total += 1;
    set_pending(*total);
}

/// Record one retained entry across all sessions.
#[cfg(not(feature = "metrics"))]
pub(crate) fn pending_added() {}

/// Record `count` released entries across all sessions.
#[cfg(feature = "metrics")]
pub(crate) fn pending_removed(count: usize) {
    let mut total = PENDING_TOTAL.lock().unwrap_or_else(PoisonError::into_inner);
    *total = total.saturating_sub(count);
    set_pending(*total);
}

/// Record `count` released entries across all sessions.
#[cfg(not(feature = "metrics"))]
pub(crate) fn pending_removed(_count: usize) {}

/// Record one inbound frame that matched no waiter.
#[cfg(feature = "metrics")]
pub(crate) fn inc_unmatched_frame() { counter!(MULTIPLEX_UNMATCHED_FRAMES).increment(1); }

/// Record one inbound frame that matched no waiter.
#[cfg(not(feature = "metrics"))]
pub(crate) fn inc_unmatched_frame() {}

/// Record one settled waiter and its publication state.
#[cfg(feature = "metrics")]
pub(crate) fn inc_settlement(published: bool) {
    let label = if published { "true" } else { "false" };
    counter!(MULTIPLEX_SETTLEMENTS, "published" => label).increment(1);
}

/// Record one settled waiter and its publication state.
#[cfg(not(feature = "metrics"))]
pub(crate) fn inc_settlement(_published: bool) {}

/// Record one admission rejection by reason.
#[cfg(feature = "metrics")]
pub(crate) fn inc_rejection(reason: &'static str) {
    counter!(MULTIPLEX_REJECTIONS, "reason" => reason).increment(1);
}

/// Record one admission rejection by reason.
#[cfg(not(feature = "metrics"))]
pub(crate) fn inc_rejection(_reason: &'static str) {}

/// Record one multiplexed session termination by reason.
#[cfg(feature = "metrics")]
pub(crate) fn inc_termination(reason: &'static str) {
    counter!(MULTIPLEX_SESSION_TERMINATIONS, "reason" => reason).increment(1);
}

/// Record one multiplexed session termination by reason.
#[cfg(not(feature = "metrics"))]
pub(crate) fn inc_termination(_reason: &'static str) {}

#[cfg(all(test, feature = "metrics"))]
#[path = "client_multiplex_tests.rs"]
mod tests;
