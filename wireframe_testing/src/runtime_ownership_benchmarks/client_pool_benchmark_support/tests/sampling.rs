//! Accounting over a sampled run: every attempt is recorded, and churn is
//! reported for the window rather than the pool's lifetime.

use std::time::{Duration, Instant};

use wireframe::{
    client::{ClientPoolConfig, PoolAcquisitionStrategy},
    test_helpers::pool_client::build_preamble_pool,
};

use super::super::measurement::{CONTENDED_WAIT_TIMEOUT, contended_round_bounded};
use crate::runtime_ownership_benchmarks::client_pool_benchmark_support::{
    AcquisitionMode,
    PoolWorkload,
    measure_contended_latency,
};

/// Every attempted burst lands in exactly one of the two buckets.
///
/// This is what makes the distribution readable: the sample count and the
/// failure count must sum to the number of attempts, so a reader can tell how
/// much of the run the statistics describe and how much they do not. The
/// property holds whether a burst succeeds or fails, so unlike the assertions
/// in `contended` it needs no retry — retrying here would be trying to steer an
/// observation the assertion does not depend on.
///
/// The sampling loop is deliberately not validated by asserting a sample count
/// of its own: on the recorded defect rate a run of this size usually succeeds
/// every burst, and an assertion that only holds on the usual path would be a
/// flake rather than a check.
#[tokio::test]
async fn sampled_bursts_account_for_every_attempt() {
    const SAMPLES: usize = 3;
    const CONTENDERS: usize = 16;
    let latency = measure_contended_latency(
        PoolWorkload {
            pool_size: 4,
            mode: AcquisitionMode::ContendedFifo,
            acquisitions: 8,
            contenders: CONTENDERS,
            strategy: PoolAcquisitionStrategy::CallerFastPath,
        },
        SAMPLES,
    )
    .await
    .expect("contended sampling failed");

    assert_eq!(
        latency.successes() + latency.failure_count(),
        SAMPLES,
        "every attempted burst must be recorded as a sample or as a failure; the retained \
         messages ({:?}) name the failures that were counted",
        latency.failures()
    );
}

/// The reported churn is the sampled run's, not the pool's lifetime total.
///
/// Every burst empties the pool and holds it empty while `contenders` callers
/// ask for capacity, so each one forces at least that many waits. Summing over
/// the run gives a floor that no per-burst reading can satisfy by itself, which
/// is what distinguishes a delta over the sampling window from a cumulative
/// counter that happens to be non-zero.
///
/// Scheduler spawns are reported beside it as task churn. They are deliberately
/// *not* asserted to a floor: `kick` spawns on every release whether or not
/// anyone is waiting, so a spawn count cannot witness contention. The waits can,
/// and they are what the floor uses.
#[tokio::test]
async fn sampled_bursts_report_this_runs_churn() {
    const SAMPLES: usize = 3;
    const CONTENDERS: usize = 16;
    let latency = measure_contended_latency(
        PoolWorkload {
            pool_size: 4,
            mode: AcquisitionMode::ContendedFifo,
            acquisitions: 8,
            contenders: CONTENDERS,
            strategy: PoolAcquisitionStrategy::CallerFastPath,
        },
        SAMPLES,
    )
    .await
    .expect("contended sampling failed");

    // Only successful bursts are floored. A failed burst is still counted in
    // `churn` — the scheduler work it cost is real — but it can fail before all
    // its contenders reach the forced-wait stage, so it cannot be assumed to
    // contribute `CONTENDERS` waits.
    let successes = latency.successes();
    assert!(
        successes > 0,
        "the floor below rests on successful bursts, and this run produced none of {SAMPLES}: a \
         burst that never succeeded parks no contenders at all, so the assertion would be vacuous"
    );
    let floor = u64::try_from(successes.saturating_mul(CONTENDERS)).unwrap_or(u64::MAX);
    assert!(
        latency.churn().capacity_waits >= floor,
        "each of {successes} successful bursts parks {CONTENDERS} contenders, so the run must \
         report at least {floor} waits; {} were reported",
        latency.churn().capacity_waits
    );
    assert_eq!(
        latency.churn().scheduler_spawns,
        0,
        "serving parked waiters must reuse the pool's scheduler task"
    );
}

/// A failed burst must reap every contender before returning.
///
/// The pool admits one waiter, so the second contender is refused with
/// `PoolSaturated` instead of parking. The witness must notice that refusal
/// rather than wait out its timeout, and the parked contender must then be
/// aborted and awaited: if it survived, it would still be competing for the
/// capacity released here and would steal a lease from the next burst.
///
/// The probe afterwards is the observable proof. It runs on the same pool, and
/// succeeds only if no stranded contender is holding or queued for the single
/// permit.
#[tokio::test]
async fn a_failed_burst_leaves_no_contender_behind() {
    let (server, pool, _preamble) =
        build_preamble_pool(ClientPoolConfig::default().pool_size(1).max_waiters(1))
            .await
            .expect("the probe pool must be constructible");
    // Keep the peer alive for the whole test so the permit probe can reuse the
    // warm socket.
    let _server = server;
    let observer = pool.task_churn_observer();
    let workload = PoolWorkload {
        pool_size: 1,
        mode: AcquisitionMode::ContendedFifo,
        acquisitions: 8,
        contenders: 2,
        strategy: PoolAcquisitionStrategy::CallerFastPath,
    };

    let started = Instant::now();
    let outcome = contended_round_bounded(workload, &pool, &observer).await;

    assert!(
        outcome.is_err(),
        "a pool that admits one waiter cannot park two contenders, so the burst must fail"
    );
    assert!(
        started.elapsed() < CONTENDED_WAIT_TIMEOUT,
        "the witness must observe the refusal instead of waiting out its timeout; the burst took \
         {:?} with a {CONTENDED_WAIT_TIMEOUT:?} witness bound",
        started.elapsed()
    );

    // If the parked contender survived the failed burst it would still be
    // waiting for the single permit, so this acquire would block behind it.
    let lease = tokio::time::timeout(Duration::from_secs(1), pool.acquire())
        .await
        .expect("a failed burst must leave the pool's capacity usable")
        .expect("the probe acquisition must succeed");
    drop(lease);
    pool.close().await;

    // Keep the compiler from treating the pool counter as unused on the early
    // failure path; the assertion below documents that the burst was refused
    // at admission, not for a scheduler fault.
    assert_eq!(
        observer.snapshot().scheduler_spawns,
        1,
        "the failed burst must not have spawned a replacement scheduler task"
    );
}
