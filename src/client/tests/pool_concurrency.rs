//! Regression coverage for response ordering across pooled leases.

use std::{
    sync::{Arc, atomic::AtomicUsize},
    time::Duration,
};

use rstest::rstest;
use tokio::{task::JoinHandle, time::timeout};

use crate::{
    client::{ClientError, ClientPoolConfig, PooledClientLease},
    serializer::BincodeSerializer,
    test_helpers::{
        ClientHello,
        Ping,
        Pong,
        PoolServerBehavior,
        PoolTestServer,
        TestClientPool,
        build_pooled_client,
        run_pool_server_scenario,
    },
    testkit::TestResult,
};

/// Keep asynchronous test steps bounded while still allowing socket teardown.
const GRACE: Duration = Duration::from_secs(1);

/// Lease type built by [`build_pooled_client`].
type TestLease = PooledClientLease<BincodeSerializer, ClientHello, ()>;

/// Acquire the first lease, send a split-phase request, and wait for the reply
/// to reach the server's late-response hold.
async fn start_pending_first_lease(
    pool: &TestClientPool,
    server: &PoolTestServer,
) -> TestResult<TestLease> {
    let lease = pool.acquire().await?;
    lease.send(&Ping(1)).await?;
    timeout(GRACE, server.wait_for_delayed_first_response()).await?;
    Ok(lease)
}

/// Acquire a second lease and spawn its call, waiting until it starts.
async fn spawn_waiting_second_call(
    pool: &TestClientPool,
) -> TestResult<JoinHandle<Result<Pong, ClientError>>> {
    let second_lease = pool.acquire().await?;
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let second_call = tokio::spawn(async move {
        let _started_sent = started_tx.send(());
        second_lease.call::<Ping, Pong>(&Ping(2)).await
    });
    started_rx.await?;
    Ok(second_call)
}

/// Release the first reply and assert the second call stays blocked.
async fn release_and_check_second_blocked(
    server: &PoolTestServer,
    second_call: &mut JoinHandle<Result<Pong, ClientError>>,
) -> TestResult<()> {
    server.release_delayed_first_response();
    timeout(GRACE, server.wait_for_delayed_first_response_attempt()).await?;
    assert!(
        timeout(Duration::from_millis(50), &mut *second_call)
            .await
            .is_err(),
        "another lease used a socket with an unread split-phase response"
    );
    Ok(())
}

/// Assert both leases receive their own replies in order.
async fn await_ordered_responses(
    first_lease: &TestLease,
    mut second_call: JoinHandle<Result<Pong, ClientError>>,
) -> TestResult<()> {
    let first_response: Pong = first_lease.receive().await?;
    assert_eq!(
        first_response,
        Pong(1),
        "first_response should equal Pong(1)"
    );

    let second_response: Pong = timeout(GRACE, &mut second_call).await???;
    assert_eq!(
        second_response,
        Pong(2),
        "second_response should equal Pong(2)"
    );
    Ok(())
}

/// Acquire and release a fresh lease after the held exchange completes.
async fn verify_released_lease(pool: &TestClientPool) -> TestResult<()> {
    let released_lease = timeout(GRACE, pool.acquire()).await??;
    drop(released_lease);
    Ok(())
}

/// A lease that owns an unread split-phase reply keeps the socket to itself.
///
/// Without the reservation, a second lease could check out the same socket and
/// read the first lease's reply as if it were its own.
#[rstest]
#[tokio::test]
async fn pending_response_blocks_another_lease_from_using_the_socket() -> TestResult {
    run_pool_server_scenario(PoolServerBehavior::LateFirstResponse, async |server| {
        let pool = build_pooled_client(
            server.addr,
            ClientPoolConfig::default()
                .pool_size(1)
                .max_in_flight_per_socket(2),
            Arc::new(AtomicUsize::new(0)),
        )
        .await?;

        let first_lease = start_pending_first_lease(&pool, server).await?;
        let mut second_call = spawn_waiting_second_call(&pool).await?;
        release_and_check_second_blocked(server, &mut second_call).await?;
        await_ordered_responses(&first_lease, second_call).await?;
        assert_eq!(
            server.connection_count(),
            1,
            "server.connection_count() should equal 1"
        );

        drop(first_lease);
        verify_released_lease(&pool).await
    })
    .await
}
