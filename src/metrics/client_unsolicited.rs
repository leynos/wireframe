//! Metrics for routed unsolicited inbound frames.
//!
//! Every metric uses a fixed label vocabulary, so packet contents and
//! correlation identifiers cannot create new series.

#[cfg(feature = "metrics")]
use metrics::counter;

/// Counter of routed inbound-frame outcomes, labelled by `outcome`.
///
/// `outcome` is one of `"reply"`, `"unsolicited"`, or `"ignore"`.
///
/// ```plaintext
/// # HELP wireframe_client_unsolicited_outcomes_total Inbound frames classified by routed operations.
/// # TYPE wireframe_client_unsolicited_outcomes_total counter
/// wireframe_client_unsolicited_outcomes_total{outcome="unsolicited"} 4
/// ```
pub const UNSOLICITED_OUTCOMES: &str = "wireframe_client_unsolicited_outcomes_total";

/// Counter of unsolicited sink failures, labelled by `reason`.
///
/// `reason` is one of `"full"`, `"closed"`, or `"rejected_pending"`.
pub const UNSOLICITED_SINK_FAILURES: &str = "wireframe_client_unsolicited_sink_failures_total";

/// Record one routed inbound-frame outcome.
#[cfg(feature = "metrics")]
pub(crate) fn inc_outcome(outcome: &'static str) {
    counter!(UNSOLICITED_OUTCOMES, "outcome" => outcome).increment(1);
}

/// Record one routed inbound-frame outcome.
#[cfg(not(feature = "metrics"))]
pub(crate) fn inc_outcome(_outcome: &'static str) {}

/// Record one unsolicited sink failure by reason.
#[cfg(feature = "metrics")]
pub(crate) fn inc_sink_failure(reason: &'static str) {
    counter!(UNSOLICITED_SINK_FAILURES, "reason" => reason).increment(1);
}

/// Record one unsolicited sink failure by reason.
#[cfg(not(feature = "metrics"))]
pub(crate) fn inc_sink_failure(_reason: &'static str) {}

#[cfg(all(test, feature = "metrics"))]
#[path = "client_unsolicited_tests.rs"]
mod tests;
