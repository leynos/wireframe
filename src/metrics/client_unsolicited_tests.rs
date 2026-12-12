//! Tests for the routed unsolicited-frame metric names and labels.

use metrics::{SharedString, Unit};
use metrics_util::{
    CompositeKey,
    debugging::{DebugValue, DebuggingRecorder},
};

use super::{inc_outcome, inc_sink_failure};

/// One recorded metric sample.
type MetricSample = (CompositeKey, Option<Unit>, Option<SharedString>, DebugValue);

/// Report whether `sample` is the counter for `name` with `label` and `value`.
fn is_counter(sample: &MetricSample, name: &str, label: (&str, &str), value: u64) -> bool {
    let (key, _, _, recorded) = sample;
    key.key().name() == name
        && key
            .key()
            .labels()
            .any(|pair| pair.key() == label.0 && pair.value() == label.1)
        && matches!(recorded, DebugValue::Counter(count) if *count == value)
}

/// Require a counter with `label` to have been recorded once.
fn require_counter(samples: &[MetricSample], name: &str, label: (&str, &str)) {
    assert!(
        samples
            .iter()
            .any(|sample| is_counter(sample, name, label, 1)),
        "{name}{{{}={}}} must be recorded once",
        label.0,
        label.1
    );
}

#[test]
fn routed_metrics_use_fixed_labels() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();

    metrics::with_local_recorder(&recorder, || {
        for outcome in ["reply", "unsolicited", "ignore"] {
            inc_outcome(outcome);
        }
        for reason in ["full", "closed", "rejected_pending"] {
            inc_sink_failure(reason);
        }
    });

    let samples = snapshotter.snapshot().into_vec();

    for outcome in ["reply", "unsolicited", "ignore"] {
        require_counter(
            &samples,
            "wireframe_client_unsolicited_outcomes_total",
            ("outcome", outcome),
        );
    }
    for reason in ["full", "closed", "rejected_pending"] {
        require_counter(
            &samples,
            "wireframe_client_unsolicited_sink_failures_total",
            ("reason", reason),
        );
    }
}
