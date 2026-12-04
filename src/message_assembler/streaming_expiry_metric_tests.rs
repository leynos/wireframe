//! The expiry counter records each evicted assembly exactly once.
//!
//! An expiry can be enforced on the admission path, where a streaming identity
//! is deferred and reported again by the next reporting purge. Counting at the
//! report would miss buffered partials evicted during admission, and counting
//! at both would double-count deferred streaming ones, so these tests pin the
//! count to the eviction itself.

use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};

use super::*;
use crate::metrics::MESSAGE_ASSEMBLIES_EXPIRED;

/// Expiries recorded since the previous reading, as `(buffered, streaming)`.
///
/// One snapshot holds both series and drains them, so both kinds are read
/// from the same snapshot.
fn drain_expiries(snapshotter: &Snapshotter) -> (u64, u64) {
    let samples = snapshotter.snapshot().into_vec();
    let count = |kind: &str| -> u64 {
        samples
            .iter()
            .filter(|(key, ..)| {
                key.key().name() == MESSAGE_ASSEMBLIES_EXPIRED
                    && key
                        .key()
                        .labels()
                        .any(|label| label.key() == "kind" && label.value() == kind)
            })
            .map(|(.., value)| match value {
                DebugValue::Counter(count) => *count,
                other => panic!("expected a counter, got {other:?}"),
            })
            .sum()
    };
    (count("buffered"), count("streaming"))
}

/// Open one streaming assembly (key 1) and one buffered assembly (key 2).
fn state_with_one_assembly_of_each_kind(start: Instant) -> MessageAssemblyState {
    let mut state = state_with_limit(1024);
    admit_first(&mut state, &first_header(1, 0, None, false), b"", start);
    let buffered_header = first_header(2, 2, None, false);
    let buffered = FirstFrameInput::new(
        &buffered_header,
        EnvelopeRouting::default(),
        Vec::new(),
        b"xy",
    )
    .expect("valid buffered first frame");
    state
        .accept_first_frame_at(buffered, start)
        .expect("buffered first frame admitted");
    state
}

#[test]
fn a_reporting_purge_counts_each_kind_it_evicts() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();

    ::metrics::with_local_recorder(&recorder, || {
        let start = Instant::now();
        let mut state = state_with_one_assembly_of_each_kind(start);

        let _evicted = state.purge_expired_at(start + TIMEOUT);

        assert_eq!(drain_expiries(&snapshotter), (1, 1));
    });
}

#[test]
fn an_admission_purge_counts_once_and_the_deferred_report_adds_nothing() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();

    ::metrics::with_local_recorder(&recorder, || {
        let start = Instant::now();
        let mut state = state_with_one_assembly_of_each_kind(start);
        let late = start + TIMEOUT;

        // Admitting an unrelated first frame sweeps both expired assemblies.
        admit_first(&mut state, &first_header(3, 0, None, false), b"", late);
        assert_eq!(
            drain_expiries(&snapshotter),
            (1, 1),
            "admission evicted one assembly of each kind"
        );

        let report = state.purge_expired_at(late);
        assert_eq!(
            reported_keys(report.streaming()),
            [MessageKey(1)],
            "the deferred streaming eviction is still reported to the caller"
        );
        assert_eq!(
            drain_expiries(&snapshotter),
            (0, 0),
            "reporting a deferred eviction must not count it again"
        );
    });
}
