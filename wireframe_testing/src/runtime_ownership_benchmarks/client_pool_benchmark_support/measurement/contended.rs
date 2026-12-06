//! The contended burst: a provably exhausted pool, then contenders racing for
//! the capacity it withholds.
//!
//! This regime exists to produce two things an uncontended run cannot: callers
//! that genuinely had to wait for capacity, and the scheduler churn that serving
//! them costs. Producing the first *reliably* is the hard part.
//!
//! An earlier revision did not produce it at all. Contenders raced behind a
//! start barrier and dropped each lease the moment they took it, so a burst of
//! `contenders × CONTENDED_ROUNDS_PER_CONTENDER` acquisitions could complete
//! without a single caller ever queuing — a start barrier makes overlap
//! *possible*, not actual, and a task that wins a permit can finish several
//! immediately-ready rounds before another is polled. Task-spawn counts were
//! then read as evidence that contention occurred, which they are not: they
//! witness the scheduler being entered, and the scheduler is entered on every
//! release.
//!
//! The regime is therefore restructured into phases. One handle first takes
//! every permit the pool can issue and holds them, which makes exhaustion a fact
//! rather than an inference: with zero free permits, every contender that asks
//! for one *must* park. The burst then waits for the pool's own counter to
//! report those parkings before releasing anything, and only afterwards runs the
//! rounds whose churn it wants to attribute to a contended pool.
//!
//! # Why waiting on a counter is not circular
//!
//! The wait is bounded by [`CONTENDED_WAIT_TIMEOUT`]. A pool whose counter never
//! moves does not pass the check by waiting forever; it fails, because the
//! timeout fires and the burst is reported as an error. The assertion the
//! harness makes afterwards — that the pool observed at least `contenders`
//! capacity waits — is therefore discriminating: it is false when the
//! instrumentation is broken. The complementary direction is covered by the
//! uncontended workloads, which assert the same counter is *zero* when the pool
//! is never exhausted, so a counter that merely increments wantonly fails there.

#[cfg(test)]
use std::future::Future;
use std::{sync::Mutex, time::Duration};

use wireframe::client::PoolTaskChurnObserver;

use super::{
    contenders::{
        BurstContenders,
        BurstError,
        BurstTarget,
        ContenderWitness,
        Contenders,
        abort_and_join_contenders,
    },
    phase::{TestHandle, TestPool},
    pool_config,
};
use crate::runtime_ownership_benchmarks::client_pool_benchmark_support::workload::{
    CONTENDED_ROUNDS_PER_CONTENDER,
    PoolWorkload,
};

/// Upper bound on a single contended burst.
///
/// This is a *safety net*, not a performance threshold, and it exists because
/// measurement found a pre-existing deadlock rather than a slow path. Sustained
/// contention can leave every tokio worker parked with waiters still queued, so
/// a burst never completes and the call site hangs forever. Observed on the
/// named baseline machine at burst 272, 808, 814, 2361, 2739, 4233, 4797,
/// 10727, and 18069 across both fairness policies, with and without the
/// per-iteration pool rebuild, and with fresh and reused handles — so the
/// trigger is contention itself, not the harness shape.
///
/// **That deadlock no longer reproduces.** Those bursts were recorded against
/// the pre-#535 scheduler, and re-testing on the post-#535 tree found zero
/// stalls across 80,000 rounds at both recorded contender counts. The bound is
/// deliberately kept anyway: the one-sided result says "no longer
/// reproducible", not "fixed", and the spurious `disconnected` error on the
/// same path still fails bursts, so a bound on a hang remains worth its cost.
///
/// A timeout turns a hang into a reported error. Without it, a benchmark run
/// and `cargo test --all-targets` (which executes `harness = false` benches in
/// Criterion's test mode) could block indefinitely. The defects are recorded in
/// `docs/runtime-ownership-baselines.md` and belong to ADR 013 / issue #647;
/// they are deliberately not fixed here, because issue #639 records baselines
/// rather than changing ownership topology.
pub const CONTENDED_BURST_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the burst waits for the pool to report the waits it forced.
///
/// Separate from [`CONTENDED_BURST_TIMEOUT`], and much shorter, because it
/// bounds a *verification* step rather than a hang: the contenders are already
/// parked by the time it starts, so the report either arrives promptly or the
/// exhaustion did not happen. A current-thread runtime crosses this loop's exit
/// condition in a handful of yields, so exceeding the bound is a real signal —
/// the pool did not exhaust, or its counter did not record it — and is worth
/// reporting rather than hanging on.
pub const CONTENDED_WAIT_TIMEOUT: Duration = Duration::from_secs(10);

/// A lease type nameable without repeating its three type parameters.
type Lease = wireframe::client::PooledClientLease<
    wireframe::serializer::BincodeSerializer,
    wireframe::test_helpers::pool_client::ClientHello,
    (),
>;

/// How many held leases empty this workload's pool.
///
/// Every slot issues `max_in_flight_per_socket` permits, so holding that many
/// leases leaves no capacity to hand out. Derived from the configuration rather
/// than assumed to be one per slot, so the exhaustion stays exact if the
/// admission limit ever changes.
fn exhaustive_holdings(workload: PoolWorkload) -> usize {
    let config = pool_config(workload);
    config
        .pool_size_value()
        .saturating_mul(config.max_in_flight_per_socket_value())
}

/// Take `count` leases and hold every one of them.
///
/// They are returned in one vector so the pool stays empty until the caller
/// drops it: releasing any one of them early would hand capacity to a contender
/// and let that contender complete without ever waiting, which is precisely the
/// outcome the witness checks for.
async fn hold_all_capacity(handle: &mut TestHandle, count: usize) -> Result<Vec<Lease>, String> {
    let mut held = Vec::with_capacity(count);
    for _ in 0..count {
        let lease = handle
            .acquire()
            .await
            .map_err(|err| format!("could not take capacity to exhaust the pool: {err}"))?;
        held.push(lease);
    }
    Ok(held)
}

/// Run one contended burst, converting a stall into an error.
///
/// The timeout exists to bound a *hang*, not to measure speed: see
/// [`CONTENDED_BURST_TIMEOUT`]. Without it a deadlocked burst never returns and
/// the caller blocks forever.
pub(crate) async fn contended_round_bounded(
    workload: PoolWorkload,
    pool: &TestPool,
    observer: &PoolTaskChurnObserver,
) -> Result<u64, BurstError> {
    let witness = ContenderWitness::new();
    contended_round_bounded_witnessed(workload, pool, observer, &witness).await
}

/// Run one bounded burst while exposing the contender witness to the caller.
///
/// The witness lets a test prove that cleanup terminated every task before the
/// burst returned, rather than relying on a later capacity probe.
pub(crate) async fn contended_round_bounded_witnessed(
    workload: PoolWorkload,
    pool: &TestPool,
    observer: &PoolTaskChurnObserver,
    witness: &ContenderWitness,
) -> Result<u64, BurstError> {
    let mut contenders = BurstContenders::new(witness);
    run_burst_once(
        BurstTarget {
            workload,
            pool,
            observer,
        },
        &mut contenders,
        CONTENDED_BURST_TIMEOUT,
    )
    .await
}

/// Run one timed burst, then reap its contenders outside the timed future.
///
/// Cleanup is outside the timeout: dropping the burst future cannot drop a
/// cleanup await that already holds the handles. If cleanup cannot finish, the
/// error is [`BurstError::Cleanup`] and the caller must stop sampling.
async fn run_burst_once(
    target: BurstTarget<'_>,
    contenders: &mut BurstContenders,
    limit: Duration,
) -> Result<u64, BurstError> {
    let BurstTarget {
        workload,
        pool,
        observer,
    } = target;
    let burst = contended_round(workload, pool, observer, contenders);
    if let Ok(result) = tokio::time::timeout(limit, burst).await {
        let cleanup = abort_and_join_contenders(contenders).await;
        match (result, cleanup) {
            (Ok(grants), Ok(())) => Ok(grants),
            (Ok(_), Err(error)) => Err(BurstError::Cleanup(error)),
            (Err(error), Ok(())) => Err(BurstError::Burst(error)),
            (Err(error), Err(cleanup_error)) => {
                Err(BurstError::Cleanup(format!("{error}; {cleanup_error}")))
            }
        }
    } else {
        let cleanup = abort_and_join_contenders(contenders).await;
        let mut error = format!(
            "contended burst did not complete within {limit:?}: every contender is stalled with \
             waiters still queued (pool acquire-path hang, last observed before #535 and not \
             reproduced since; see docs/runtime-ownership-baselines.md and issue #647)"
        );
        match cleanup {
            Ok(()) => Err(BurstError::Burst(error)),
            Err(cleanup_error) => {
                error.push_str("; ");
                error.push_str(&cleanup_error);
                Err(BurstError::Cleanup(error))
            }
        }
    }
}

/// Drive the production timeout branch with a deterministic hang.
///
/// The hang happens after the burst has spawned its contenders, so the
/// production timeout and cleanup path run exactly as they do for a real
/// stall rather than through a separate test harness.
#[cfg(test)]
pub(crate) async fn contended_round_bounded_hanging_for_test(
    workload: PoolWorkload,
    pool: &TestPool,
    witness: &ContenderWitness,
    limit: Duration,
) -> Result<u64, BurstError> {
    let observer = pool.task_churn_observer();
    let mut contenders = BurstContenders::new(witness);
    contenders.hang_after_spawn = true;
    run_burst_once(
        BurstTarget {
            workload,
            pool,
            observer: &observer,
        },
        &mut contenders,
        limit,
    )
    .await
}

/// Run a burst future under a timeout, reaping its contenders on expiry.
///
/// The burst future only borrows the contender record, so a timeout leaves the
/// tasks available for an abort-and-await before this returns.
#[cfg(test)]
pub(crate) async fn run_burst_with_timeout<F>(
    contenders: &mut BurstContenders,
    burst: F,
    limit: Duration,
) -> Result<F::Output, String>
where
    F: Future,
{
    if let Ok(output) = tokio::time::timeout(limit, burst).await {
        abort_and_join_contenders(contenders).await?;
        Ok(output)
    } else {
        let cleanup = abort_and_join_contenders(contenders).await;
        let mut error = format!("contended burst did not complete within {limit:?}");
        if let Err(cleanup_error) = cleanup {
            error.push_str("; ");
            error.push_str(&cleanup_error);
        }
        Err(error)
    }
}

/// Empty the pool, prove contenders had to wait for it, then run the rounds.
///
/// The leases taken to empty the pool are scaffolding, not measured work, and
/// are deliberately excluded from the returned grant count. Contenders stay in
/// the record between phases, so the bounded wrapper can abort and await them if
/// the future is dropped mid-burst.
async fn contended_round(
    workload: PoolWorkload,
    pool: &TestPool,
    observer: &PoolTaskChurnObserver,
    contenders: &mut BurstContenders,
) -> Result<u64, String> {
    let contender_count = workload.mode.contenders(workload.contenders);
    let mut holdings_handle = pool.handle();
    let held = hold_all_capacity(&mut holdings_handle, exhaustive_holdings(workload)).await?;
    let held_count = held.len();

    // Snapshot after the pool is empty, so the witness below counts only the
    // waits this burst forced rather than any an earlier phase left behind.
    let waits_before = observer.snapshot().capacity_waits;

    // Spawn the contenders, then wait for the pool to report them parking.
    // Nothing is released until that report arrives, which is what makes the
    // parked waiters an observed fact rather than a hopeful one.
    contenders.contenders = Some(Contenders::spawn(
        pool,
        contender_count,
        1,
        &contenders.witness,
    ));
    #[cfg(test)]
    if contenders.hang_after_spawn {
        std::future::pending::<()>().await;
    }
    let Some(blocked) = contenders.contenders.as_ref() else {
        return Err("contenders missing immediately after spawn".to_owned());
    };
    let reported =
        awaits_forced_waits(observer, waits_before, contender_count, blocked.failures()).await;

    // Release the holdings as a unit, so every permit returns at once and the
    // parked contenders are served one at a time as each drops the lease it
    // just took. Done before propagating the witness error: a burst that could
    // not observe its waiters still has to give the pool its capacity back.
    drop(held);
    // The outer wrapper reaps the contenders after this future ends, so a
    // timeout cannot cancel cleanup that has already taken the handles.
    reported?;

    let Some(blocked_join) = contenders.contenders.as_mut() else {
        return Err("contenders missing after the wait witness".to_owned());
    };
    let blocked_grants = blocked_join.join().await?;
    contenders.contenders = None;
    if blocked_grants == 0 {
        return Err(format!(
            "a burst that held all {held_count} permits granted no contended lease"
        ));
    }

    contenders.contenders = Some(Contenders::spawn(
        pool,
        contender_count,
        CONTENDED_ROUNDS_PER_CONTENDER,
        &contenders.witness,
    ));
    let Some(churn) = contenders.contenders.as_mut() else {
        return Err("contenders missing after the blocked phase".to_owned());
    };
    let churn_grants = churn.join().await?;
    contenders.contenders = None;
    Ok(blocked_grants.saturating_add(churn_grants))
}

/// Wait until the pool reports the waits the exhaustion forced.
///
/// Polls the counter with yields rather than blocking on a notification,
/// because nothing in the pool signals the moment a waiter parks. The poll is
/// bounded by [`CONTENDED_WAIT_TIMEOUT`], so a counter that never moves produces
/// an error instead of a hang — which is what keeps the harness's later
/// assertion on this counter meaningful.
///
/// A contender refusal is checked on every poll. Without that, a pool whose
/// admission limit rejects a contender would leave this loop waiting for a wait
/// that can never be recorded, and the burst would spend the whole witness
/// timeout before reporting a failure the contender already observed.
async fn awaits_forced_waits(
    observer: &PoolTaskChurnObserver,
    waits_before: u64,
    contenders: usize,
    failures: &Mutex<Vec<String>>,
) -> Result<u64, String> {
    let expected = u64::try_from(contenders).unwrap_or(u64::MAX);
    let target = waits_before.saturating_add(expected);

    let pending = async {
        loop {
            if let Some(first) = first_failure(failures) {
                return Err(format!(
                    "a contender failed before every forced wait was observed: {first}"
                ));
            }
            let waits = observer.snapshot().capacity_waits;
            if waits >= target {
                return Ok(waits);
            }
            tokio::task::yield_now().await;
        }
    };

    match tokio::time::timeout(CONTENDED_WAIT_TIMEOUT, pending).await {
        Ok(result) => result,
        Err(_elapsed) => Err(format!(
            "pool was exhausted, so {contenders} contenders had to wait for capacity, but only {} \
             waits were recorded within {CONTENDED_WAIT_TIMEOUT:?}; the exhaustion or its \
             instrumentation is not working",
            observer
                .snapshot()
                .capacity_waits
                .saturating_sub(waits_before)
        )),
    }
}

/// Copy the first contender failure, if one has been recorded.
fn first_failure(failures: &Mutex<Vec<String>>) -> Option<String> {
    let guard = match failures.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    guard.first().cloned()
}
