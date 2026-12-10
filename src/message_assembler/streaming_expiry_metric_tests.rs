//! The expiry counter records each evicted assembly exactly once.
//!
//! An expiry can be enforced on the admission path, where a streaming identity
//! is deferred and reported again by the next reporting purge. Counting at the
//! report would miss buffered partials evicted during admission, and counting
//! at both would double-count deferred streaming ones, so these tests pin the
//! count to the eviction itself.

use std::collections::HashMap;

use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};
use proptest::{prelude::*, test_runner::TestCaseResult};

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

/// One generated mutation of the observed state.
#[derive(Clone, Copy, Debug)]
enum Step {
    /// Admit an incomplete assembly, unless its key is still live.
    Admit {
        /// Protocol message key.
        key: u8,
        /// Whether the assembly is streaming or buffered.
        streaming: bool,
        /// Arrival time, in milliseconds from the base instant.
        at_ms: u64,
    },
    /// Run a reporting purge at an explicit instant.
    Purge {
        /// Purge time, in milliseconds from the base instant.
        at_ms: u64,
    },
}

/// A live assembly the model still expects to see.
#[derive(Clone, Copy)]
struct Live {
    /// Whether the assembly is streaming or buffered.
    streaming: bool,
    /// Instant its first frame was admitted at.
    start: Instant,
}

/// Timeout used by the generated states.
const PROPERTY_TIMEOUT: Duration = Duration::from_millis(20);

/// Whether `step` is a duplicate admission that neither side applies.
fn is_skipped(step: Step, live: &HashMap<u8, Live>) -> bool {
    matches!(step, Step::Admit { key, .. } if live.contains_key(&key))
}

/// Advance the model clock to the step's time and return its instant.
fn step_instant(step: Step, now_ms: &mut u64, base: Instant) -> Instant {
    *now_ms = (*now_ms).max(match step {
        Step::Admit { at_ms, .. } | Step::Purge { at_ms } => at_ms,
    });
    base + Duration::from_millis(*now_ms)
}

/// Evict the model's due assemblies at `now`, returning their kind counts.
fn sweep_due(live: &mut HashMap<u8, Live>, now: Instant) -> (u64, u64) {
    let due: Vec<u8> = live
        .iter()
        .filter(|(_, entry)| now.saturating_duration_since(entry.start) >= PROPERTY_TIMEOUT)
        .map(|(key, _)| *key)
        .collect();
    let mut expected = (0_u64, 0_u64);
    for key in due {
        let entry = live.remove(&key).expect("the due assembly is live");
        if entry.streaming {
            expected.1 += 1;
        } else {
            expected.0 += 1;
        }
    }
    expected
}

/// One admission to apply, with its key, kind and arrival instant.
#[derive(Clone, Copy)]
struct Start {
    /// Protocol message key.
    key: u8,
    /// Whether the assembly is streaming or buffered.
    streaming: bool,
    /// Instant of the first frame's arrival.
    now: Instant,
}

/// Apply one admission to the state and record it in the model.
fn admit_one(state: &mut MessageAssemblyState, live: &mut HashMap<u8, Live>, start: Start) {
    let Start {
        key,
        streaming,
        now,
    } = start;
    let header = first_header(u64::from(key), 2, Some(4), false);
    if streaming {
        admit_first(state, &header, b"ab", now);
    } else {
        let input = FirstFrameInput::new(&header, EnvelopeRouting::default(), Vec::new(), b"ab")
            .expect("the header lengths match the body");
        state
            .accept_first_frame_at(input, now)
            .expect("the first frame is admitted");
    }
    live.insert(
        key,
        Live {
            streaming,
            start: now,
        },
    );
}

/// Run one generated sequence against a fresh recorder and model.
///
/// A step is applied to both the state and the model, and the counters are
/// drained and compared after every step. A duplicate admission is skipped
/// before either side sees it: the state is not called, so nothing sweeps.
fn check_steps(steps: &[Step]) -> TestCaseResult {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    ::metrics::with_local_recorder(&recorder, || {
        let mut state = MessageAssemblyState::new(
            NonZeroUsize::new(1024).expect("the size limit is non-zero"),
            PROPERTY_TIMEOUT,
        );
        let base = Instant::now();
        let mut live: HashMap<u8, Live> = HashMap::new();
        let mut now_ms = 0_u64;
        for &step in steps {
            if is_skipped(step, &live) {
                continue;
            }
            let now = step_instant(step, &mut now_ms, base);
            let expected = sweep_due(&mut live, now);
            match step {
                Step::Admit { key, streaming, .. } => {
                    admit_one(
                        &mut state,
                        &mut live,
                        Start {
                            key,
                            streaming,
                            now,
                        },
                    );
                }
                Step::Purge { .. } => {
                    let _purged = state.purge_expired_at(now);
                }
            }
            prop_assert_eq!(drain_expiries(&snapshotter), expected);
        }
        Ok(())
    })
}

proptest! {
    /// Every eviction is counted once, whichever path evicts it.
    ///
    /// The model applies the same deadline rule as the state at each step:
    /// every assembly whose age has reached the timeout is evicted by that
    /// step's sweep, whether the step is an admission or a reporting purge.
    /// A deferred streaming report therefore cannot add a second count.
    #[test]
    fn every_eviction_is_counted_once_across_paths(
        steps in prop::collection::vec(
            prop_oneof![
                (1_u8..=6, any::<bool>(), 0_u64..=120)
                    .prop_map(|(key, streaming, at_ms)| Step::Admit { key, streaming, at_ms }),
                (0_u64..=120).prop_map(|at_ms| Step::Purge { at_ms }),
            ],
            1..12,
        )
    ) {
        check_steps(&steps)?;
    }
}

/// A duplicate admission performs no state call, so it must not sweep.
///
/// The state is only called for a step the model applies. Removing an expired
/// entry for a skipped duplicate would make the model expect an eviction the
/// state never performs.
#[test]
fn a_duplicate_admission_does_not_sweep_expiry() {
    check_steps(&[
        Step::Admit {
            key: 1,
            streaming: false,
            at_ms: 0,
        },
        Step::Admit {
            key: 2,
            streaming: false,
            at_ms: 10,
        },
        Step::Admit {
            key: 2,
            streaming: false,
            at_ms: 20,
        },
        Step::Purge { at_ms: 20 },
    ])
    .expect("the model and the state agree");
}
