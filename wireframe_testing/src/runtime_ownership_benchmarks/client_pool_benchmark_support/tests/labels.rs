//! What each regime's label advertises, and that it matches what it runs.

use wireframe::client::PoolAcquisitionStrategy;

use crate::runtime_ownership_benchmarks::client_pool_benchmark_support::{
    AcquisitionMode,
    PoolWorkload,
};

/// Workload with the defaults every pinned label in this module uses.
fn labelled_workload(mode: AcquisitionMode, strategy: PoolAcquisitionStrategy) -> PoolWorkload {
    PoolWorkload {
        pool_size: 4,
        mode,
        acquisitions: 256,
        contenders: 16,
        strategy,
    }
}

/// Each regime's label names the parameter that actually drives it.
///
/// A contended burst is not driven by [`PoolWorkload::acquisitions`] — the
/// measurement path never reads it — so a contended label that reported
/// `acquisitions_256` would advertise a parameter the run did not honour. The
/// label states `rounds_{CONTENDED_ROUNDS_PER_CONTENDER}` instead, and this
/// test is what stops the two regimes from silently drifting back together.
#[rstest::rstest]
#[case(AcquisitionMode::Uncontended, "acquisitions_256")]
#[case(AcquisitionMode::ContendedFifo, "rounds_8")]
#[case(AcquisitionMode::ContendedRoundRobin, "rounds_8")]
fn labels_name_the_parameter_each_regime_honours(
    #[case] mode: AcquisitionMode,
    #[case] expected_fragment: &str,
) {
    let label = labelled_workload(mode, PoolAcquisitionStrategy::CallerFastPath).label();

    assert!(
        label.contains(expected_fragment),
        "a {mode:?} label must report {expected_fragment}: {label}"
    );
    if mode.is_contended() {
        assert!(
            !label.contains("acquisitions_"),
            "a contended label must not advertise the acquisitions field it ignores: {label}"
        );
    }
}

/// The route is part of the label, so the two arms cannot collide in Criterion.
///
/// Both arms run in one binary; an identical label would make the second arm
/// overwrite the first's saved result instead of comparing against it.
#[rstest::rstest]
#[case(AcquisitionMode::Uncontended)]
#[case(AcquisitionMode::ContendedFifo)]
#[case(AcquisitionMode::ContendedRoundRobin)]
fn labels_name_the_acquisition_route(#[case] mode: AcquisitionMode) {
    let actor_only = labelled_workload(mode, PoolAcquisitionStrategy::ActorOnly).label();
    let fast_path = labelled_workload(mode, PoolAcquisitionStrategy::CallerFastPath).label();

    assert!(
        actor_only.ends_with("strategy_actor_only"),
        "the actor-only arm must be labelled as such: {actor_only}"
    );
    assert!(
        fast_path.ends_with("strategy_caller_fast_path"),
        "the fast-path arm must be labelled as such: {fast_path}"
    );
    assert_ne!(
        actor_only, fast_path,
        "the two arms must not share a Criterion id"
    );
}

/// Every label is pinned verbatim, not merely searched for a fragment.
///
/// A reader comparing a recorded baseline against a new run needs the label to
/// identify exactly the workload that produced it. Pinning the whole string is
/// what makes any accidental parameter change a test failure rather than a new
/// row nobody notices.
#[test]
fn labels_are_pinned_verbatim_for_both_routes() {
    let cases = [
        (
            labelled_workload(
                AcquisitionMode::Uncontended,
                PoolAcquisitionStrategy::ActorOnly,
            ),
            "uncontended_pool_4_acquisitions_256_contenders_1_strategy_actor_only",
        ),
        (
            labelled_workload(
                AcquisitionMode::Uncontended,
                PoolAcquisitionStrategy::CallerFastPath,
            ),
            "uncontended_pool_4_acquisitions_256_contenders_1_strategy_caller_fast_path",
        ),
        (
            labelled_workload(
                AcquisitionMode::ContendedFifo,
                PoolAcquisitionStrategy::ActorOnly,
            ),
            "contended_fifo_pool_4_contenders_16_rounds_8_strategy_actor_only",
        ),
        (
            labelled_workload(
                AcquisitionMode::ContendedFifo,
                PoolAcquisitionStrategy::CallerFastPath,
            ),
            "contended_fifo_pool_4_contenders_16_rounds_8_strategy_caller_fast_path",
        ),
        (
            labelled_workload(
                AcquisitionMode::ContendedRoundRobin,
                PoolAcquisitionStrategy::ActorOnly,
            ),
            "contended_round_robin_pool_4_contenders_16_rounds_8_strategy_actor_only",
        ),
        (
            labelled_workload(
                AcquisitionMode::ContendedRoundRobin,
                PoolAcquisitionStrategy::CallerFastPath,
            ),
            "contended_round_robin_pool_4_contenders_16_rounds_8_strategy_caller_fast_path",
        ),
    ];

    for (workload, expected) in cases {
        assert_eq!(workload.label(), expected);
    }
}

#[test]
fn uncontended_mode_runs_exactly_one_contender() {
    let workload = PoolWorkload {
        pool_size: 4,
        mode: AcquisitionMode::Uncontended,
        acquisitions: 8,
        contenders: 64,
        strategy: PoolAcquisitionStrategy::CallerFastPath,
    };
    assert!(
        workload
            .label()
            .ends_with("contenders_1_strategy_caller_fast_path"),
        "uncontended acquisition must not fan out: {}",
        workload.label()
    );
}
