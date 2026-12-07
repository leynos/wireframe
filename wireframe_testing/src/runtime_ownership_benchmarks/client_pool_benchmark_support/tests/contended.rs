//! The contended slow path: rejection rules, observed waits, and churn.

use wireframe::client::PoolAcquisitionStrategy;

use crate::runtime_ownership_benchmarks::client_pool_benchmark_support::{
    AcquisitionMode,
    BurstError,
    MeasurementError,
    PoolMeasurement,
    PoolWorkload,
    contended_fifo_pool_workloads,
    measure_pool_acquisition,
};

/// Attempts allowed before a contended burst is reported as a failure.
///
/// The contended acquire path intermittently fails a burst with a spurious
/// `disconnected`. On the named baseline machine the post-#535 rate reaches
/// roughly one burst in 73 at 8 contenders on the FIFO policy. The cases below
/// assert what a contended burst *can* produce, so they retry a bounded number
/// of times rather than failing the suite on an interleaving that predates this
/// work and is recorded by issue #639 against issue #647. Eight attempts makes
/// a false failure vanishingly unlikely without hiding a burst that never
/// succeeds: a pool that failed every attempt is a different and much more
/// serious defect, and is reported as such.
const CONTENDED_BURST_ATTEMPTS: usize = 8;

#[test]
fn fifo_baseline_workloads_cover_each_pool_size_and_can_contend() {
    let workloads = contended_fifo_pool_workloads();

    assert_eq!(
        workloads
            .iter()
            .map(|workload| workload.pool_size)
            .collect::<Vec<_>>(),
        [1, 1, 4, 4, 16, 16],
        "each size must appear once per acquisition route"
    );
    assert_eq!(
        workloads
            .iter()
            .map(|workload| workload.contenders)
            .collect::<Vec<_>>(),
        [16, 16, 16, 16, 17, 17],
        "the 16-slot workload needs one extra contender to observe a wait"
    );
    assert!(
        workloads
            .iter()
            .all(|workload| workload.mode == AcquisitionMode::ContendedFifo),
        "every canonical FIFO workload must use the FIFO policy"
    );
    assert_eq!(
        workloads
            .iter()
            .map(|workload| workload.strategy)
            .collect::<Vec<_>>(),
        [
            PoolAcquisitionStrategy::ActorOnly,
            PoolAcquisitionStrategy::CallerFastPath,
            PoolAcquisitionStrategy::ActorOnly,
            PoolAcquisitionStrategy::CallerFastPath,
            PoolAcquisitionStrategy::ActorOnly,
            PoolAcquisitionStrategy::CallerFastPath,
        ],
        "the routes must alternate within each pool size"
    );
    for workload in &workloads {
        assert!(
            workload.validate().is_ok(),
            "{} must exceed its slot count to enter the contended path",
            workload.label()
        );
    }
    assert_eq!(
        workloads
            .iter()
            .map(|workload| workload.label())
            .collect::<Vec<_>>(),
        [
            "contended_fifo_pool_1_contenders_16_rounds_8_strategy_actor_only",
            "contended_fifo_pool_1_contenders_16_rounds_8_strategy_caller_fast_path",
            "contended_fifo_pool_4_contenders_16_rounds_8_strategy_actor_only",
            "contended_fifo_pool_4_contenders_16_rounds_8_strategy_caller_fast_path",
            "contended_fifo_pool_16_contenders_17_rounds_8_strategy_actor_only",
            "contended_fifo_pool_16_contenders_17_rounds_8_strategy_caller_fast_path",
        ],
        "the pinned labels must name the route as well as the parameters"
    );
}

/// Run one contended burst, retrying the acquire path's known spurious failures.
///
/// Both recorded failure modes — the spurious `disconnected`, and the stall
/// that [`CONTENDED_BURST_TIMEOUT`](super::super::CONTENDED_BURST_TIMEOUT)
/// converts into an error — surface as `Err`, so the retry does not inspect
/// error text. Returns the first successful observation, or the last error if
/// every attempt failed.
///
/// The error is accumulated with `unwrap_or` rather than `expect`: this helper
/// lives outside any `#[test]`, so the workspace's test-only `expect_used`
/// allowance does not cover it.
async fn contended_burst_with_retry(
    workload: PoolWorkload,
) -> Result<PoolMeasurement, MeasurementError> {
    let mut last_error = None;
    for _ in 0..CONTENDED_BURST_ATTEMPTS {
        match measure_pool_acquisition(workload, 1).await {
            Ok(measurement) => return Ok(measurement),
            // A cleanup failure does not prove termination; retrying could
            // measure against a contaminated runtime.
            Err(error @ MeasurementError::Burst(BurstError::Cleanup(_))) => return Err(error),
            Err(error) => last_error = Some(error),
        }
    }

    let last = last_error
        .as_ref()
        .map_or_else(|| "no error recorded".to_owned(), ToString::to_string);
    Err(MeasurementError::Failed(format!(
        "contended burst failed in all {CONTENDED_BURST_ATTEMPTS} attempts; last: {last}"
    )))
}

#[tokio::test]
async fn contended_mode_needs_more_contenders_than_slots() {
    let error = measure_pool_acquisition(
        PoolWorkload {
            pool_size: 16,
            mode: AcquisitionMode::ContendedFifo,
            acquisitions: 8,
            contenders: 4,
            strategy: PoolAcquisitionStrategy::CallerFastPath,
        },
        1,
    )
    .await
    .expect_err("contenders that cannot exhaust the pool must be rejected");

    assert!(
        error
            .to_string()
            .contains("needs more contenders than pool slots"),
        "unexpected: {error}"
    );
}

/// A successful contended burst must also deliver leases and exercise the scheduler.
#[rstest::rstest]
#[case::one_slot_fifo(1, 16, AcquisitionMode::ContendedFifo)]
#[case::four_slots_fifo(4, 16, AcquisitionMode::ContendedFifo)]
#[case::four_slots_round_robin(4, 16, AcquisitionMode::ContendedRoundRobin)]
#[tokio::test]
async fn contended_acquisition_grants_leases(
    #[case] pool_size: usize,
    #[case] contenders: usize,
    #[case] mode: AcquisitionMode,
) -> Result<(), String> {
    assert_contended_grants(pool_size, contenders, mode).await
}

/// Check successful bursts share the same capacity and progress contract.
///
/// Both routes run the same workload, so a difference in the counters is a
/// property of the route rather than of the scenario. The actor-only arm must
/// report no caller-side grants; the fast-path arm must report at least the
/// scaffolding leases taken to exhaust the pool.
async fn assert_contended_grants(
    pool_size: usize,
    contenders: usize,
    mode: AcquisitionMode,
) -> Result<(), String> {
    for strategy in crate::runtime_ownership_benchmarks::ACQUISITION_STRATEGIES {
        let measurement = contended_burst_with_retry(PoolWorkload {
            pool_size,
            mode,
            acquisitions: 8,
            contenders,
            strategy,
        })
        .await
        .map_err(|error| error.to_string())?;

        assert!(
            measurement.capacity_waits >= u64::try_from(contenders).unwrap_or(u64::MAX),
            "a {strategy:?} burst that empties a {pool_size}-slot pool and holds it empty must \
             park every one of {contenders} contenders, but {} waits were recorded",
            measurement.capacity_waits
        );
        assert!(
            measurement.contended(),
            "the measurement must classify itself as contended"
        );
        assert_eq!(
            measurement.scheduler_spawns, 0,
            "handing capacity to parked waiters must reuse the pool's scheduler task"
        );
        assert!(
            measurement.acquisitions >= 1,
            "contended contenders must still be granted leases"
        );
        match strategy {
            PoolAcquisitionStrategy::ActorOnly => assert_eq!(
                measurement.immediate_grants, 0,
                "the actor-only arm must route every acquisition through the mailbox"
            ),
            PoolAcquisitionStrategy::CallerFastPath => assert!(
                measurement.immediate_grants >= 1,
                "the fast-path arm must grant its capacity-holding leases without the actor"
            ),
        }
    }
    Ok(())
}

/// The size-16 workload used to be excluded from the suite because of a
/// spurious `disconnected` refusal. The persistent scheduler prunes cancelled
/// waiters and reports typed life-cycle errors, so it runs unconditionally now.
#[tokio::test]
async fn sixteen_slots_fifo_grants_leases() -> Result<(), String> {
    assert_contended_grants(16, 17, AcquisitionMode::ContendedFifo).await
}
