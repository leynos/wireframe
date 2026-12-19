//! Unit tests for the `PoolHandle` fairness API.

use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::Poll,
    time::Duration,
};

use rstest::{fixture, rstest};
use tokio::{
    sync::Mutex,
    time::{advance, timeout},
};

use crate::{
    client::{ClientPoolConfig, PoolFairnessPolicy, PoolTaskChurnObserver},
    test_helpers::{
        Ping,
        Pong,
        PoolServerBehavior,
        TestClientPool,
        acquire_and_record,
        build_pooled_client,
        run_pool_server_scenario,
    },
    testkit::TestResult,
};

/// Yield until the pool records `target` capacity waits.
pub(super) async fn wait_for_capacity_waits(observer: &PoolTaskChurnObserver, target: u64) {
    timeout(Duration::from_secs(1), async {
        while observer.snapshot().capacity_waits < target {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the acquisition should enter the capacity wait before the deadline");
}

/// Poll a future once, returning its first result without yielding.
///
/// Spawning a task does not poll it synchronously, so a test that needs a new
/// acquisition to have attempted admission before another task can be served
/// polls it here instead of relying on scheduler order.
pub(super) async fn poll_once<F: Future>(mut future: Pin<&mut F>) -> Poll<F::Output> {
    std::future::poll_fn(|cx| Poll::Ready(future.as_mut().poll(cx))).await
}

#[rustfmt::skip]
#[fixture]
fn client_pool_config() -> ClientPoolConfig {
    ClientPoolConfig::default()
}

pub(super) async fn run_handle_pool_scenario<F>(config: ClientPoolConfig, body: F) -> TestResult
where
    F: AsyncFnOnce(&TestClientPool) -> TestResult,
{
    run_pool_server_scenario(PoolServerBehavior::EchoPong, async move |server| {
        let pool = build_pooled_client(server.addr, config, Arc::new(AtomicUsize::new(0))).await?;
        body(&pool).await
    })
    .await
}

#[rstest]
#[tokio::test(flavor = "current_thread")]
async fn round_robin_handles_share_one_socket_fairly(
    client_pool_config: ClientPoolConfig,
) -> TestResult {
    run_handle_pool_scenario(
        client_pool_config
            .pool_size(1)
            .max_in_flight_per_socket(1)
            .fairness_policy(PoolFairnessPolicy::RoundRobin),
        async |pool| {
            let grants = Arc::new(Mutex::new(Vec::new()));
            let first = pool.handle();
            let second = pool.handle();

            let left = tokio::spawn(acquire_and_record(first, "a", 3, Arc::clone(&grants)));
            let right = tokio::spawn(acquire_and_record(second, "b", 3, Arc::clone(&grants)));
            let (left_result, right_result) = tokio::join!(left, right);
            left_result??;
            right_result??;

            let observed = grants.lock().await.clone();
            assert_eq!(observed.len(), 6, "expected 6 total grants");

            let a_count = observed.iter().filter(|&label| *label == "a").count();
            let b_count = observed.iter().filter(|&label| *label == "b").count();
            assert_eq!(a_count, 3, "expected 3 grants for session-a");
            assert_eq!(b_count, 3, "expected 3 grants for session-b");

            for i in 1..observed.len() {
                let prev = observed.get(i - 1).expect("valid index i-1");
                let curr = observed.get(i).expect("valid index i");
                assert_ne!(prev, curr, "expected strict alternation at position {i}");
            }
            Ok(())
        },
    )
    .await
}

#[rstest]
#[tokio::test(flavor = "current_thread")]
async fn fifo_policy_preserves_wait_order(client_pool_config: ClientPoolConfig) -> TestResult {
    run_handle_pool_scenario(
        client_pool_config
            .pool_size(1)
            .max_in_flight_per_socket(1)
            .fairness_policy(PoolFairnessPolicy::Fifo),
        async |pool| {
            let blocker = pool.acquire().await?;
            let grants = Arc::new(Mutex::new(Vec::new()));

            let first = tokio::spawn(acquire_and_record(
                pool.handle(),
                "first",
                1,
                Arc::clone(&grants),
            ));
            tokio::task::yield_now().await;
            let second = tokio::spawn(acquire_and_record(
                pool.handle(),
                "second",
                1,
                Arc::clone(&grants),
            ));
            tokio::task::yield_now().await;
            let third = tokio::spawn(acquire_and_record(
                pool.handle(),
                "third",
                1,
                Arc::clone(&grants),
            ));
            tokio::task::yield_now().await;

            drop(blocker);
            first.await??;
            second.await??;
            third.await??;

            let observed = grants.lock().await.clone();
            assert_eq!(observed, vec!["first", "second", "third"]);
            Ok(())
        },
    )
    .await
}

#[rstest]
#[tokio::test(flavor = "current_thread")]
async fn handle_acquire_respects_back_pressure(client_pool_config: ClientPoolConfig) -> TestResult {
    run_handle_pool_scenario(client_pool_config.pool_size(1), async |pool| {
        let mut first = pool.handle();
        let mut second = pool.handle();

        let held_lease = first.acquire().await?;
        let blocked = timeout(Duration::from_millis(25), second.acquire()).await;
        assert!(blocked.is_err(), "second handle should stay blocked");

        drop(held_lease);
        let recovered = timeout(Duration::from_millis(100), second.acquire()).await?;
        let _recovered = recovered?;
        Ok(())
    })
    .await
}

#[rstest]
#[tokio::test(flavor = "current_thread")]
async fn handle_acquire_dropped_waiter_does_not_leak_capacity(
    client_pool_config: ClientPoolConfig,
) -> TestResult {
    run_handle_pool_scenario(client_pool_config.pool_size(1), async |pool| {
        let mut holder = pool.handle();
        let mut waiter1 = pool.handle();
        let mut waiter2 = pool.handle();

        let held_lease = holder.acquire().await?;

        let waiter1_task = tokio::spawn(async move { waiter1.acquire().await });
        let waiter2_task = tokio::spawn(async move { waiter2.acquire().await });

        tokio::time::sleep(Duration::from_millis(25)).await;

        waiter1_task.abort();
        drop(waiter1_task.await);

        drop(held_lease);

        let lease2 = timeout(Duration::from_millis(100), waiter2_task).await???;
        drop(lease2);

        let mut later = pool.handle();
        let _lease3 = timeout(Duration::from_millis(100), later.acquire()).await??;
        Ok(())
    })
    .await
}

/// One pooled handle exchange: the payloads sent and the restart that follows.
struct HandleExchange {
    /// First request payload and the response expected for it.
    first: u8,
    /// Second request payload and the response expected for it.
    second: u8,
    /// Whether the handle must be recycled before the second call.
    recycle: bool,
}

/// Run a handle exchange against a pooled server and check its preamble use.
async fn run_handle_exchange(
    config: ClientPoolConfig,
    busy_timeout: Duration,
    exchange: HandleExchange,
) -> TestResult {
    let preamble_callback_count = Arc::new(AtomicUsize::new(0));
    run_pool_server_scenario(PoolServerBehavior::EchoPong, async move |server| {
        let pool =
            build_pooled_client(server.addr, config, Arc::clone(&preamble_callback_count)).await?;
        let mut handle = pool.handle();

        let first: Pong = handle.call(&Ping(exchange.first)).await?;
        assert_eq!(first, Pong(exchange.first));
        if exchange.recycle {
            advance(busy_timeout).await;
            tokio::task::yield_now().await;
        }
        let second: Pong = handle.call(&Ping(exchange.second)).await?;
        assert_eq!(second, Pong(exchange.second));

        let expected = usize::from(exchange.recycle) + 1;
        assert_eq!(preamble_callback_count.load(Ordering::SeqCst), expected);
        assert_eq!(server.preamble_count(), expected);
        assert_eq!(server.connection_count(), expected);
        Ok(())
    })
    .await
}

#[rstest]
#[tokio::test]
async fn handle_path_preserves_warm_reuse_and_preamble(
    client_pool_config: ClientPoolConfig,
) -> TestResult {
    run_handle_exchange(
        client_pool_config.pool_size(1),
        Duration::ZERO,
        HandleExchange {
            first: 7,
            second: 8,
            recycle: false,
        },
    )
    .await
}

#[rstest]
#[tokio::test(start_paused = true, flavor = "current_thread")]
async fn handle_path_recycles_after_idle_timeout(
    client_pool_config: ClientPoolConfig,
) -> TestResult {
    let idle_timeout = Duration::from_millis(50);
    run_handle_exchange(
        client_pool_config.pool_size(1).idle_timeout(idle_timeout),
        idle_timeout + idle_timeout,
        HandleExchange {
            first: 1,
            second: 2,
            recycle: true,
        },
    )
    .await
}
