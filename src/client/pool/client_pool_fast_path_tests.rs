//! Deterministic coverage of the caller-side immediate grant.
//!
//! The fast path is a race: it re-checks the pending-acquisition gate after it
//! has taken a permit. These tests pause the caller between those two steps
//! through the same barrier seam `shutdown_notified_after_check` uses, so each
//! interleaving is described rather than timed. Every case also proves the
//! rejected permit was returned: the pool either serves a later acquisition or
//! releases its core and slot.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize},
    },
    time::Duration,
};

use tokio::{
    sync::{Barrier, oneshot},
    time::timeout,
};

use super::{
    super::{
        core::FastPathProbeGate,
        test_support::{wait_for_capacity_waits, wait_for_core_drops},
    },
    tests::{TestPool, test_pool_with_gate},
};
use crate::client::ClientError;

/// Unwrap a refused acquisition without requiring the lease to be `Debug`.
fn expect_error<T>(result: Result<T, ClientError>, message: &str) -> ClientError {
    let Err(error) = result else {
        panic!("{message}");
    };
    error
}

/// Wait on a test barrier under the suite's one-second bound.
///
/// A probe that fails or panics before reaching the gate must fail the test
/// rather than leave it waiting for a party that will never arrive.
async fn await_gate(barrier: &Barrier, message: &str) {
    timeout(Duration::from_secs(1), barrier.wait())
        .await
        .expect(message);
}

/// Prove a later acquisition succeeds and the pool's storage is released.
async fn assert_capacity_returned(pool: TestPool, drops: &Arc<AtomicUsize>) {
    let mut later_handle = pool.handle();
    let later = timeout(Duration::from_secs(1), later_handle.acquire())
        .await
        .expect("capacity must remain usable after the interleaving")
        .expect("the later acquisition must receive a lease");
    drop(later);
    drop(later_handle);
    drop(pool);
    wait_for_core_drops(
        drops,
        2,
        "the rejected probe must not retain the core or its slot",
    )
    .await;
}

/// A gate whose two barriers the test can also wait on.
struct ObservableGate {
    /// Gate installed on the pool core.
    gate: FastPathProbeGate,
    /// Signalled once the fast-path probe holds its permit.
    reached: Arc<Barrier>,
    /// Released by the test to let the probe re-check.
    resume: Arc<Barrier>,
}

impl ObservableGate {
    /// Build a two-party gate the pool and the test share.
    fn new() -> Self {
        let reached = Arc::new(Barrier::new(2));
        let resume = Arc::new(Barrier::new(2));
        Self {
            gate: FastPathProbeGate {
                pause_once: AtomicBool::new(true),
                reached: Arc::clone(&reached),
                resume: Arc::clone(&resume),
            },
            reached,
            resume,
        }
    }
}

/// A queued slow acquisition that holds its lease until released.
struct HoldingWaiter {
    /// Task driving the acquisition.
    task: tokio::task::JoinHandle<()>,
    /// Signalled once the lease is held.
    acquired: oneshot::Receiver<()>,
    /// Releases the lease when sent on.
    release: oneshot::Sender<()>,
}

/// Spawn a slow acquisition that holds its lease until the test releases it.
fn spawn_holding_waiter(pool: &TestPool) -> HoldingWaiter {
    let mut handle = pool.handle();
    let (acquired_tx, acquired) = oneshot::channel();
    let (release, release_rx) = oneshot::channel();
    let task = tokio::spawn(async move {
        let lease = handle
            .acquire()
            .await
            .expect("the queued waiter must be served");
        let _sent = acquired_tx.send(());
        let _released = release_rx.await;
        drop(lease);
    });
    HoldingWaiter {
        task,
        acquired,
        release,
    }
}

/// An actor-routed acquisition that arrives during the probe takes priority.
///
/// The probe has already taken the only permit when the slow caller queues.
/// The post-probe re-check must therefore reject the probe, return its permit,
/// and let the scheduler serve the queued waiter first. The slow task holds its
/// lease until released, which makes "the fast caller did not overtake it" an
/// observed fact rather than a timing assumption.
#[tokio::test]
async fn a_pending_actor_waiter_is_served_before_an_in_flight_probe() {
    let drops = Arc::new(AtomicUsize::new(0));
    let gate = ObservableGate::new();
    let pool = test_pool_with_gate(Some(Arc::clone(&drops)), Some(gate.gate));
    let observer = pool.task_churn_observer();

    let mut fast_handle = pool.handle();
    let fast = tokio::spawn(async move { fast_handle.acquire().await });
    await_gate(&gate.reached, "the probe must reach the post-probe gate").await;

    let waiter = spawn_holding_waiter(&pool);

    wait_for_capacity_waits(
        &observer,
        1,
        "the slow acquisition must queue behind the in-flight probe",
    )
    .await;

    // The probe re-checks now and must fall back to the actor.
    await_gate(&gate.resume, "the probe must reach the resume gate").await;

    timeout(Duration::from_secs(1), waiter.acquired)
        .await
        .expect("the queued waiter must receive the released permit first")
        .expect("the slow waiter must signal its grant");
    assert!(
        !fast.is_finished(),
        "the fast-path caller must not overtake a queued waiter, but its acquisition completed \
         while the waiter still held the only lease"
    );

    waiter
        .release
        .send(())
        .expect("the slow lease must be releasable");
    let fast_lease = timeout(Duration::from_secs(1), fast)
        .await
        .expect("the fast-path caller must be served after the waiter releases")
        .expect("the fast-path task must not panic")
        .expect("the fast-path caller must receive a lease");
    drop(fast_lease);
    timeout(Duration::from_secs(1), waiter.task)
        .await
        .expect("the slow task must finish")
        .expect("the slow task must not panic");
    assert_eq!(
        observer.handle_deregistrations(),
        2,
        "both handles registered with the actor, so both must deregister on drop"
    );

    assert_capacity_returned(pool, &drops).await;
}

/// A close during the probe is observed by the post-probe re-check.
#[tokio::test]
async fn close_during_an_in_flight_probe_reports_pool_closed() {
    let drops = Arc::new(AtomicUsize::new(0));
    let gate = ObservableGate::new();
    let pool = test_pool_with_gate(Some(Arc::clone(&drops)), Some(gate.gate));

    let mut probe_handle = pool.handle();
    let probe = tokio::spawn(async move { probe_handle.acquire().await });
    await_gate(&gate.reached, "the probe must reach the post-probe gate").await;

    let mut other_handle = pool.handle();
    let close = tokio::spawn(async move { pool.close().await });
    timeout(Duration::from_secs(1), close)
        .await
        .expect("the pool must close cleanly")
        .expect("the close task must not panic");

    await_gate(&gate.resume, "the probe must resume after the close").await;

    let probe_outcome = timeout(Duration::from_secs(1), probe)
        .await
        .expect("the probe task must finish after the close")
        .expect("the probe task must not panic");
    let probe_result = expect_error(
        probe_outcome,
        "a probe that loses the close race must not grant a lease",
    );
    assert!(
        matches!(probe_result, ClientError::PoolClosed),
        "a closed pool must report the typed closure error: {probe_result}"
    );

    let other_outcome = timeout(Duration::from_secs(1), other_handle.acquire())
        .await
        .expect("a closed pool must answer a later acquisition promptly");
    let other_result = expect_error(
        other_outcome,
        "a closed pool must refuse later acquisitions",
    );
    assert!(
        matches!(other_result, ClientError::PoolClosed),
        "a closed pool must keep reporting the typed closure error: {other_result}"
    );

    drop(other_handle);
    wait_for_core_drops(
        &drops,
        2,
        "a rejected probe must release the core and slot after close",
    )
    .await;
}

/// A scheduler failure during the probe is observed by the re-check.
#[tokio::test]
async fn scheduler_failure_during_an_in_flight_probe_reports_scheduler_failed() {
    let gate = ObservableGate::new();
    let pool = test_pool_with_gate(None, Some(gate.gate));

    let mut probe_handle = pool.handle();
    let probe = tokio::spawn(async move { probe_handle.acquire().await });
    await_gate(&gate.reached, "the probe must reach the post-probe gate").await;

    let TestPool {
        core,
        scheduler,
        task,
    } = pool;
    scheduler.panic_for_test();
    let join = tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("the injected panic must terminate the scheduler promptly");
    assert!(
        join.is_err_and(|error| error.is_panic()),
        "the scheduler task must report the injected panic"
    );

    await_gate(&gate.resume, "the probe must resume after the failure").await;

    let probe_outcome = timeout(Duration::from_secs(1), probe)
        .await
        .expect("the probe task must finish after the failure")
        .expect("the probe task must not panic");
    let probe_result = expect_error(
        probe_outcome,
        "a probe that loses the failure race must not grant a lease",
    );
    assert!(
        matches!(probe_result, ClientError::SchedulerFailed),
        "an abnormal termination must be distinguishable from closure: {probe_result}"
    );
    assert!(
        core.try_acquire_permit().is_some(),
        "the rejected probe must return its permit to the pool"
    );

    drop(scheduler);
    drop(core);
}

/// An idle handle must not keep the pool's sockets alive after close.
#[tokio::test]
async fn an_idle_handle_does_not_keep_the_core_alive_after_close() {
    let drops = Arc::new(AtomicUsize::new(0));
    let pool = test_pool_with_gate(Some(Arc::clone(&drops)), None);
    let handle = pool.handle();
    pool.close().await;
    wait_for_core_drops(
        &drops,
        2,
        "close must release the core and its slot even while a handle survives",
    )
    .await;
    drop(handle);
}

/// Uncontended acquisition stays on the caller-side path and is counted.
#[tokio::test]
async fn uncontended_acquire_grants_immediately_and_releases_without_deregistering() {
    let pool = test_pool_with_gate(None, None);
    let observer = pool.task_churn_observer();

    {
        let mut handle = pool.handle();
        for _ in 0..4 {
            let lease = handle
                .acquire()
                .await
                .expect("an uncontended acquire must succeed");
            drop(lease);
        }
    }

    assert_eq!(
        observer.immediate_grants(),
        4,
        "every uncontended acquisition must be granted by the caller"
    );
    assert_eq!(
        observer.snapshot().capacity_waits,
        0,
        "an uncontended burst must never park"
    );
    // A handle that only took the fast path never registered with the actor,
    // so dropping it cannot have sent a deregistration. The actor still owns
    // its scheduler task and the pool closes cleanly.
    assert_eq!(
        observer.handle_deregistrations(),
        0,
        "an idle pool.acquire() must not register or deregister a handle"
    );
    pool.close().await;
}
