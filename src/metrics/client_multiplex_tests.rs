//! Tests for the multiplex client metric names and labels.

use metrics::{SharedString, Unit};
use metrics_util::{
    CompositeKey,
    debugging::{DebugValue, DebuggingRecorder},
};

use super::{
    MULTIPLEX_PENDING,
    MULTIPLEX_REJECTIONS,
    MULTIPLEX_SESSION_TERMINATIONS,
    MULTIPLEX_SETTLEMENTS,
    MULTIPLEX_UNMATCHED_FRAMES,
    inc_rejection,
    inc_settlement,
    inc_termination,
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

/// Require a counter with `label` to have been recorded once.
fn require_counter(samples: &[MetricSample], name: &str, label: (&str, &str)) {
    assert!(
        samples
            .iter()
            .any(|sample| is_counter(sample, name, Some(label), 1)),
        "{name}{{{}={}}} must be recorded once",
        label.0,
        label.1
    );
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
        for reason in [
            "peer_eof",
            "closed",
            "handles_dropped",
            "read_error",
            "write_error",
            "driver_dropped",
        ] {
            inc_termination(reason);
        }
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
        require_counter(&samples, MULTIPLEX_SETTLEMENTS, ("published", published));
    }
    for reason in ["limit", "duplicate", "closed"] {
        require_counter(&samples, MULTIPLEX_REJECTIONS, ("reason", reason));
    }
    for reason in [
        "peer_eof",
        "closed",
        "handles_dropped",
        "read_error",
        "write_error",
        "driver_dropped",
    ] {
        require_counter(&samples, MULTIPLEX_SESSION_TERMINATIONS, ("reason", reason));
    }
}
