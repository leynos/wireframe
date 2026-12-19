//! Accounting over a sampled run: every attempt is recorded, and churn is
//! reported for the window rather than the pool's lifetime.

use std::time::{Duration, Instant};

use wireframe::{
    client::{ClientPoolConfig, PoolAcquisitionStrategy},
    test_helpers::pool_client::build_preamble_pool,
};

use super::super::measurement::{
    BurstContenders,
    BurstError,
    CONTENDED_WAIT_TIMEOUT,
    ContenderWitness,
    abort_and_join_contenders,
    contended_round_bounded_hanging_for_test,
    contended_round_bounded_witnessed,
    run_burst_with_timeout,
};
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
/// The witness counters are the direct cleanup proof: both tasks are gone
/// (`live == 0`) and the refused contender's round has completed
/// (`completed == 1`), immediately after the burst returns and before any
/// further await. The capacity probe afterwards establishes only that the
/// pool's permit is usable again.
#[tokio::test]
async fn a_failed_burst_leaves_no_contender_behind() {
    let (mut server, pool, _preamble) =
        build_preamble_pool(ClientPoolConfig::default().pool_size(1).max_waiters(1))
            .await
            .expect("the probe pool must be constructible");
    // Keep the peer alive for the whole test so the permit probe can reuse the
    // warm socket.
    let observer = pool.task_churn_observer();
    let witness = ContenderWitness::new();
    let workload = PoolWorkload {
        pool_size: 1,
        mode: AcquisitionMode::ContendedFifo,
        acquisitions: 8,
        contenders: 2,
        strategy: PoolAcquisitionStrategy::CallerFastPath,
    };

    let started = Instant::now();
    let outcome = contended_round_bounded_witnessed(workload, &pool, &observer, &witness).await;

    assert!(
        matches!(outcome, Err(BurstError::Burst(_))),
        "a refused contender proves termination, so the failure must be an ordinary burst error"
    );
    // Read the witness immediately: an await here would let a stranded task
    // finish and hide the failure this assertion exists to catch.
    assert_eq!(
        witness.live(),
        0,
        "the failed burst must abort and await every contender before returning"
    );
    assert_eq!(
        witness.completed(),
        1,
        "the refused contender completes; the parked contender must be aborted, not completed"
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
    server.shutdown().await.expect("pool test server shutdown");

    // Keep the compiler from treating the pool counter as unused on the early
    // failure path; the assertion below documents that the burst was refused
    // at admission, not for a scheduler fault.
    assert_eq!(
        observer.snapshot().scheduler_spawns,
        1,
        "the failed burst must not have spawned a replacement scheduler task"
    );
}

/// A production timeout aborts and reaps every contender before returning.
///
/// This drives the production timeout and cleanup branch with a deterministic
/// hang after the contenders have spawned, rather than a separate test-only
/// wrapper.
#[tokio::test]
async fn a_production_timeout_reaps_every_contender() {
    let (mut server, pool, _preamble) =
        build_preamble_pool(ClientPoolConfig::default().pool_size(1))
            .await
            .expect("the timeout pool must be constructible");
    let witness = ContenderWitness::new();
    let workload = PoolWorkload {
        pool_size: 1,
        mode: AcquisitionMode::ContendedFifo,
        acquisitions: 8,
        contenders: 4,
        strategy: PoolAcquisitionStrategy::CallerFastPath,
    };

    let outcome = contended_round_bounded_hanging_for_test(
        workload,
        &pool,
        &witness,
        Duration::from_millis(50),
    )
    .await;

    assert!(
        matches!(outcome, Err(BurstError::Burst(_))),
        "a stalled burst must report an ordinary failure after its cleanup succeeds"
    );
    assert_eq!(
        witness.live(),
        0,
        "the production timeout must abort and await every contender"
    );
    // The teardown drops the retained holdings, so a contender may complete a
    // round before it is aborted; `live == 0` is the proof that none survives.

    let lease = tokio::time::timeout(Duration::from_secs(1), pool.acquire())
        .await
        .expect("the timed-out burst must leave the pool usable")
        .expect("the probe acquisition must succeed");
    drop(lease);
    pool.close().await;
    server.shutdown().await.expect("pool test server shutdown");
}

/// A cleanup timeout retains the handles and reports a fatal cleanup error.
///
/// `sample_bursts` stops on this error rather than reusing a pool whose
/// contenders may still be running.
#[tokio::test]
async fn a_cleanup_timeout_keeps_the_handles_and_stops_the_run() {
    let (mut server, pool, _preamble) =
        build_preamble_pool(ClientPoolConfig::default().pool_size(1))
            .await
            .expect("the cleanup pool must be constructible");
    let mut holder = pool.handle();
    let held = holder
        .acquire()
        .await
        .expect("the test must hold the only permit");
    let witness = ContenderWitness::new();
    let mut contenders = BurstContenders::for_test(&witness);
    contenders.spawn_for_test(&pool, 4, 1);
    contenders.set_cleanup_delay(Duration::from_secs(10));

    let cleanup = abort_and_join_contenders(&mut contenders).await;

    assert!(
        cleanup.is_err(),
        "cleanup that cannot finish within its bound must report an error"
    );
    assert_eq!(
        witness.live(),
        4,
        "a timed-out cleanup must leave its handles available rather than losing them"
    );
    drop(held);
    pool.close().await;
    server.shutdown().await.expect("pool test server shutdown");
}

/// A timed-out burst must abort and await every contender before returning.
///
/// The outer timeout drops the burst future, so the contenders are cleaned up
/// from a slot rather than by the round's own error path. The witness proves
/// that cleanup awaited them: no task is live and no acquisition round
/// completed once the timeout returns. If the abort were not awaited, a live
/// contender could still compete in the next sample.
#[tokio::test]
async fn a_timed_out_burst_reaps_every_contender() {
    let (mut server, pool, _preamble) =
        build_preamble_pool(ClientPoolConfig::default().pool_size(1))
            .await
            .expect("the timeout pool must be constructible");
    let mut holder = pool.handle();
    let held = holder
        .acquire()
        .await
        .expect("the test must hold the only permit");

    let witness = ContenderWitness::new();
    let mut contenders = BurstContenders::for_test(&witness);
    contenders.spawn_for_test(&pool, 4, 1);
    let timed_out = run_burst_with_timeout(
        &mut contenders,
        std::future::pending::<()>(),
        Duration::from_millis(50),
    )
    .await;

    assert!(
        timed_out.is_err(),
        "a burst future that never completes must be reported as a timeout"
    );
    assert_eq!(
        witness.live(),
        0,
        "the timeout must abort and await every contender before returning"
    );
    assert_eq!(
        witness.completed(),
        0,
        "a contender blocked on the held permit must not complete a round"
    );

    drop(held);
    let lease = tokio::time::timeout(Duration::from_secs(1), pool.acquire())
        .await
        .expect("the timed-out burst must leave the pool's capacity usable")
        .expect("the probe acquisition must succeed");
    drop(lease);
    pool.close().await;
    server.shutdown().await.expect("pool test server shutdown");
}
