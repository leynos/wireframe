//! Tests for the multiplex client metric names and labels.

use metrics::{SharedString, Unit};
use metrics_util::{
    CompositeKey,
    debugging::{DebugValue, DebuggingRecorder},
};

use super::{
    MULTIPLEX_PENDING,
    MULTIPLEX_REJECTIONS,
    MULTIPLEX_SETTLEMENTS,
    MULTIPLEX_UNMATCHED_FRAMES,
    inc_rejection,
    inc_settlement,
    inc_unmatched_frame,
    set_pending,
};

/// One recorded metric sample.
type MetricSample = (CompositeKey, Option<Unit>, Option<SharedString>, DebugValue);

/// Report whether `sample` is the counter for `name` with `value`.
fn is_counter(sample: &MetricSample, name: &str, label: Option<(&str, &str)>, value: u64) -> bool {
    let (key, _, _, recorded) = sample;
    let matches_label = label.is_none_or(|(label_key, label_value)| {
        key.key()
            .labels()
            .any(|pair| pair.key() == label_key && pair.value() == label_value)
    });
    key.key().name() == name
        && matches_label
        && matches!(recorded, DebugValue::Counter(count) if *count == value)
}

/// Return the recorded gauge for `name`.
fn gauge_value(samples: &[MetricSample], name: &str) -> Option<f64> {
    samples.iter().find_map(|(key, _, _, value)| {
        if key.key().name() != name {
            return None;
        }
        match value {
            DebugValue::Gauge(total) => Some(total.into_inner()),
            _ => None,
        }
    })
}

#[test]
fn multiplex_metrics_use_fixed_labels() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();

    metrics::with_local_recorder(&recorder, || {
        set_pending(3);
        inc_unmatched_frame();
        inc_settlement(true);
        inc_settlement(false);
        inc_rejection("limit");
        inc_rejection("duplicate");
        inc_rejection("closed");
    });

    let samples = snapshotter.snapshot().into_vec();

    assert_eq!(gauge_value(&samples, MULTIPLEX_PENDING), Some(3.0));
    assert!(
        samples
            .iter()
            .any(|sample| is_counter(sample, MULTIPLEX_UNMATCHED_FRAMES, None, 1)),
        "the unmatched-frame counter must be recorded once"
    );
    for published in ["true", "false"] {
        assert!(
            samples.iter().any(|sample| is_counter(
                sample,
                MULTIPLEX_SETTLEMENTS,
                Some(("published", published)),
                1
            )),
            "settlements must record published={published}"
        );
    }
    for reason in ["limit", "duplicate", "closed"] {
        assert!(
            samples.iter().any(|sample| is_counter(
                sample,
                MULTIPLEX_REJECTIONS,
                Some(("reason", reason)),
                1
            )),
            "rejections must record reason={reason}"
        );
    }
}
