//! Metrics for expired connection inactivity deadlines.
//!
//! An inactivity deadline expires quietly: the protocol decides what to do,
//! and a closed idle connection is a normal completion rather than an error.
//! The counter here is therefore the aggregate signal that connections are
//! going idle, and what the protocol chose to do about it.
//!
//! The one label has a fixed vocabulary, so neither connection identifiers nor
//! peer addresses can create new series.

#[cfg(feature = "metrics")]
use metrics::counter;

use crate::inactivity::InactivityDecision;

/// Name of the counter tracking expired connection inactivity deadlines.
///
/// The `decision` label is always `"close"`, `"rearm"`, or `"disarm"`: what
/// the connection did once its deadline had expired.
///
/// ```plaintext
/// # HELP wireframe_inactivity_expiries_total Expired connection inactivity deadlines.
/// # TYPE wireframe_inactivity_expiries_total counter
/// wireframe_inactivity_expiries_total{decision="close"} 12
/// wireframe_inactivity_expiries_total{decision="rearm"} 3
/// ```
pub const INACTIVITY_EXPIRIES: &str = "wireframe_inactivity_expiries_total";

/// Record one expired inactivity deadline and the decision taken for it.
#[cfg(feature = "metrics")]
pub(crate) fn inc_inactivity_expiry(decision: InactivityDecision) {
    counter!(INACTIVITY_EXPIRIES, "decision" => decision.as_str()).increment(1);
}

/// Record one expired inactivity deadline and the decision taken for it.
///
/// This function is a no-op when the `metrics` feature is disabled.
#[cfg(not(feature = "metrics"))]
pub(crate) fn inc_inactivity_expiry(_decision: InactivityDecision) {}

#[cfg(all(test, feature = "metrics", not(loom)))]
mod tests {
    //! Tests for the bounded inactivity-expiry metric label.

    use metrics_util::debugging::{DebugValue, DebuggingRecorder};
    use rstest::rstest;

    use super::{INACTIVITY_EXPIRIES, inc_inactivity_expiry};
    use crate::inactivity::InactivityDecision;

    #[rstest]
    #[case::close(InactivityDecision::Close, "close")]
    #[case::rearm(InactivityDecision::Rearm, "rearm")]
    #[case::disarm(InactivityDecision::Disarm, "disarm")]
    fn an_expiry_is_counted_under_its_decision(
        #[case] decision: InactivityDecision,
        #[case] label: &str,
    ) {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();

        ::metrics::with_local_recorder(&recorder, || inc_inactivity_expiry(decision));

        let samples = snapshotter.snapshot().into_vec();
        let [(key, _, _, value)] = samples.as_slice() else {
            panic!("expected exactly one sample, found {}", samples.len());
        };
        assert_eq!(key.key().name(), INACTIVITY_EXPIRIES);
        let labels: Vec<_> = key
            .key()
            .labels()
            .map(|entry| (entry.key(), entry.value()))
            .collect();
        assert_eq!(labels, vec![("decision", label)]);
        assert!(matches!(value, DebugValue::Counter(1)));
    }
}
