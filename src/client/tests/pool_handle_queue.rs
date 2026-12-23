//! Queueing and fairness tests for the `PoolHandle` fairness API.

use std::{sync::Arc, time::Duration};

use rstest::{fixture, rstest};
use tokio::{sync::Mutex, time::timeout};

use super::pool_handle::{poll_once, run_handle_pool_scenario, wait_for_capacity_waits};
use crate::{
    client::{ClientError, ClientPoolConfig, PoolFairnessPolicy},
    test_helpers::acquire_and_record,
    testkit::TestResult,
};

// rustfmt collapses simple fixtures into one line, which triggers unused_braces.
#[rustfmt::skip]
#[fixture]
fn client_pool_config() -> ClientPoolConfig {
    ClientPoolConfig::default()
}

/// A waiter that is already queued takes priority over a new fast-path caller.
///
/// The newcomer starts immediately after the held lease is released, before
/// the actor has been polled. Its probe finds the released permit, but the
/// queued waiter's pending acquisition is still in flight, so the post-probe
/// re-check must reject the grant and queue the newcomer behind it. Both
/// fairness policies serve the incumbent first.
#[rstest]
#[case(PoolFairnessPolicy::Fifo)]
#[case(PoolFairnessPolicy::RoundRobin)]
#[tokio::test(flavor = "current_thread")]
async fn queued_waiter_is_served_before_an_immediate_caller(
    #[case] policy: PoolFairnessPolicy,
) -> TestResult {
    run_handle_pool_scenario(
        ClientPoolConfig::default()
            .pool_size(1)
            .max_in_flight_per_socket(1)
            .fairness_policy(policy),
        async |pool| {
            let observer = pool.task_churn_observer();
            let mut blocker = pool.handle();
            let held = blocker.acquire().await?;
            let waits_before = observer.snapshot().capacity_waits;
            let grants = Arc::new(Mutex::new(Vec::new()));

            let waiter = tokio::spawn(acquire_and_record(
                pool.handle(),
                "waiter",
                1,
                Arc::clone(&grants),
            ));
            wait_for_capacity_waits(&observer, waits_before + 1).await;

            drop(held);
            // Poll the acquisition itself, not a helper that yields after
            // taking the lease: an immediate grant makes `acquire()` return
            // `Ready` on this first poll, while a correct enqueue returns
            // `Pending`. Polling while the waiter's pending guard is alive also
            // guarantees the race is attempted before the actor can serve the
            // waiter.
            let mut newcomer_handle = pool.handle();
            let mut newcomer = std::pin::pin!(newcomer_handle.acquire());
            let first_poll = poll_once(newcomer.as_mut()).await;
            assert!(
                first_poll.is_pending(),
                "the newcomer must enqueue behind the pending waiter instead of granting \
                 immediately"
            );

            waiter.await??;
            let newcomer_lease = newcomer.await?;
            grants.lock().await.push("newcomer");
            drop(newcomer_lease);

            let observed = grants.lock().await.clone();
            assert_eq!(
                observed,
                vec!["waiter", "newcomer"],
                "the queued waiter must be served before a caller that arrives after it"
            );
            assert!(
                observer.immediate_grants() >= 1,
                "the pool must have used its caller-side path for the uncontended leases"
            );
            Ok(())
        },
    )
    .await
}

/// An idle pool never parks and never registers the ephemeral handle.
#[rstest]
#[tokio::test(flavor = "current_thread")]
async fn idle_acquisitions_use_the_caller_path_and_never_park(
    client_pool_config: ClientPoolConfig,
) -> TestResult {
    run_handle_pool_scenario(client_pool_config, async |pool| {
        let observer = pool.task_churn_observer();
        let deregistrations_before = observer.handle_deregistrations();

        for _ in 0..8 {
            let lease = pool.acquire().await?;
            drop(lease);
        }

        assert_eq!(
            observer.immediate_grants(),
            8,
            "idle grants come from caller"
        );
        assert_eq!(
            observer.snapshot().capacity_waits,
            0,
            "idle pool never parks"
        );
        assert_eq!(
            observer.handle_deregistrations(),
            deregistrations_before,
            "no handle churn"
        );
        Ok(())
    })
    .await
}

/// A full waiter queue refuses a new acquisition with the typed limit.
#[rstest]
#[tokio::test(flavor = "current_thread")]
async fn a_full_waiter_queue_reports_pool_saturated(
    client_pool_config: ClientPoolConfig,
) -> TestResult {
    run_handle_pool_scenario(
        client_pool_config
            .pool_size(1)
            .max_in_flight_per_socket(1)
            .max_waiters(1),
        async |pool| {
            let observer = pool.task_churn_observer();
            let mut holder = pool.handle();
            let held = holder.acquire().await?;
            let waits_before = observer.snapshot().capacity_waits;

            let mut waiter = pool.handle();
            let waiting = tokio::spawn(async move { waiter.acquire().await });
            wait_for_capacity_waits(&observer, waits_before + 1).await;

            let Err(error) = pool.acquire().await else {
                return Err("a full waiter queue must refuse a new acquisition".into());
            };
            assert!(
                matches!(error, ClientError::PoolSaturated { limit: 1 }),
                "a full queue must report its configured limit: {error}"
            );

            drop(held);
            let lease = timeout(Duration::from_secs(1), waiting).await???;
            drop(lease);
            Ok(())
        },
    )
    .await
}
