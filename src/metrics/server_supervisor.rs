//! Server-supervisor termination and cancellation metrics.

#[cfg(all(feature = "metrics", not(loom)))]
use ::metrics::counter;

#[cfg(not(loom))]
use super::server_cancellation::ServerCancellationReason;

/// Name of the counter tracking abnormal server-supervisor terminations.
///
/// ```plaintext
/// # HELP wireframe_server_supervisor_abnormal_terminations_total Count of abnormal server-supervisor terminations.
/// # TYPE wireframe_server_supervisor_abnormal_terminations_total counter
/// wireframe_server_supervisor_abnormal_terminations_total 1
/// ```
pub const SERVER_SUPERVISOR_ABNORMAL_TERMINATIONS: &str =
    "wireframe_server_supervisor_abnormal_terminations_total";

/// Name of the counter tracking server-supervisor cancellation requests.
///
/// The `reason` label is always either `"graceful"`, when the supplied
/// shutdown future resolved, or `"dropped"`, when the supervisor future was
/// dropped before graceful shutdown completed. The latter includes task abort.
///
/// ```plaintext
/// # HELP wireframe_server_supervisor_cancellations_total Count of server-supervisor cancellation requests.
/// # TYPE wireframe_server_supervisor_cancellations_total counter
/// wireframe_server_supervisor_cancellations_total{reason="graceful"} 1
/// ```
pub const SERVER_SUPERVISOR_CANCELLATIONS: &str = "wireframe_server_supervisor_cancellations_total";

/// Record an abnormal server-supervisor termination.
#[cfg(all(feature = "metrics", not(loom)))]
pub(crate) fn inc_server_supervisor_abnormal_termination() {
    counter!(SERVER_SUPERVISOR_ABNORMAL_TERMINATIONS).increment(1);
}

/// Record an abnormal server-supervisor termination.
///
/// This function is a no-op when the `metrics` feature is disabled.
#[cfg(all(not(feature = "metrics"), not(loom)))]
pub(crate) fn inc_server_supervisor_abnormal_termination() {}

/// Record a server-supervisor cancellation request with a bounded reason.
#[cfg(all(feature = "metrics", not(loom)))]
pub(crate) fn inc_server_supervisor_cancellation(reason: ServerCancellationReason) {
    counter!(SERVER_SUPERVISOR_CANCELLATIONS, "reason" => reason.as_str()).increment(1);
}

/// Record a server-supervisor cancellation request with a bounded reason.
///
/// This function is a no-op when the `metrics` feature is disabled.
#[cfg(all(not(feature = "metrics"), not(loom)))]
pub(crate) fn inc_server_supervisor_cancellation(_reason: ServerCancellationReason) {}
