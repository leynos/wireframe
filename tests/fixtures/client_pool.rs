//! `ClientPoolWorld` fixture for rstest-bdd pooled-client scenarios.

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use rstest::fixture;
use tokio::time::timeout;
use wireframe::{
    client::{ClientError, ClientPoolConfig},
    test_helpers::{
        Ping,
        Pong,
        PoolServerBehavior,
        PoolTestServer,
        TestClientPool,
        build_pooled_client,
    },
};
pub use wireframe_testing::TestResult;

use crate::pool_scenario_guard as guard;

/// Bound on the cancellation scenario's waits and teardown.
const CANCELLATION_GRACE: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum CancelledCallCapacity {
    /// The post-cancellation acquire has not been attempted.
    #[default]
    NotChecked,
    /// A fresh lease was granted after the cancellation completed.
    Released,
}

#[derive(Default)]
struct InFlightLimitOutcome {
    blocked_third_acquire: bool,
    recovered_after_release: bool,
}

/// Progress observed after cancelling an operation on a retained lease.
#[derive(Default)]
struct RetainedLeaseRecovery {
    /// The same lease completed a fresh call after the cancellation.
    same_lease_completed: bool,
    /// A second lease on the same slot completed its call.
    second_lease_completed: bool,
}

pub struct ClientPoolWorld {
    pool: Option<Arc<TestClientPool>>,
    server: Option<PoolTestServer>,
    preamble_callback_count: Arc<AtomicUsize>,
    in_flight_limit: InFlightLimitOutcome,
    blocked_waiter_within_limit: bool,
    rejected_waiter_above_limit: bool,
    reconnected_after_idle: bool,
    cancelled_call_capacity: CancelledCallCapacity,
    retained_lease_recovery: RetainedLeaseRecovery,
}

impl Default for ClientPoolWorld {
    fn default() -> Self {
        Self {
            pool: None,
            server: None,
            preamble_callback_count: Arc::new(AtomicUsize::new(0)),
            in_flight_limit: InFlightLimitOutcome::default(),
            blocked_waiter_within_limit: false,
            rejected_waiter_above_limit: false,
            reconnected_after_idle: false,
            cancelled_call_capacity: CancelledCallCapacity::NotChecked,
            retained_lease_recovery: RetainedLeaseRecovery::default(),
        }
    }
}

#[rustfmt::skip]
#[fixture]
pub fn client_pool_world() -> ClientPoolWorld {
    ClientPoolWorld::default()
}

impl guard::HasPoolServer for ClientPoolWorld {
    fn server_mut(&mut self) -> &mut Option<PoolTestServer> { &mut self.server }
}

/// Assert a fresh lease completes a call after the cancelled one drained.
async fn assert_recovered_call(pool: &TestClientPool) -> TestResult {
    let lease = timeout(CANCELLATION_GRACE, pool.acquire()).await??;
    let response: Pong = lease.call(&Ping(2)).await?;
    if response != Pong(2) {
        return Err(format!("unexpected response after cancellation: {response:?}").into());
    }
    Ok(())
}

impl ClientPoolWorld {
    async fn start_server(&mut self) -> TestResult {
        guard::replace_pool_server(&mut self.server, PoolTestServer::start().await?).await
    }

    async fn start_late_server_and_pool(&mut self, max_in_flight: usize) -> TestResult {
        guard::replace_pool_server(
            &mut self.server,
            PoolTestServer::start_with_behavior(PoolServerBehavior::LateFirstResponse).await?,
        )
        .await?;
        self.connect_pool(
            ClientPoolConfig::default()
                .pool_size(1)
                .max_in_flight_per_socket(max_in_flight),
        )
        .await
    }

    async fn connect_pool(&mut self, config: ClientPoolConfig) -> TestResult {
        let addr = self.server.as_ref().ok_or("server missing")?.addr;
        let pool = build_pooled_client(addr, config, self.preamble_callback_count.clone()).await?;
        self.pool = Some(Arc::new(pool));
        Ok(())
    }

    pub async fn run_warm_reuse_scenario(&mut self) -> TestResult {
        guard::run_guarded_scenario(self, Self::warm_reuse_scenario).await
    }

    async fn warm_reuse_scenario(&mut self) -> TestResult {
        self.start_server().await?;
        self.connect_pool(ClientPoolConfig::default().pool_size(1))
            .await?;
        let pool = self.pool.as_ref().ok_or("pool missing")?;

        let lease = pool.acquire().await?;
        let first: Pong = lease.call(&Ping(7)).await?;
        if first != Pong(7) {
            return Err(format!("unexpected first response: {first:?}").into());
        }
        drop(lease);

        let second_lease = pool.acquire().await?;
        let second: Pong = second_lease.call(&Ping(8)).await?;
        if second != Pong(8) {
            return Err(format!("unexpected second response: {second:?}").into());
        }

        Ok(())
    }

    pub async fn run_in_flight_limit_scenario(&mut self) -> TestResult {
        guard::run_guarded_scenario(self, Self::in_flight_limit_scenario).await
    }

    async fn in_flight_limit_scenario(&mut self) -> TestResult {
        self.start_server().await?;
        self.connect_pool(
            ClientPoolConfig::default()
                .pool_size(1)
                .max_in_flight_per_socket(2),
        )
        .await?;
        let pool = self.pool.as_ref().ok_or("pool missing")?;

        let first = pool.acquire().await?;
        let second = pool.acquire().await?;
        self.in_flight_limit.blocked_third_acquire =
            timeout(Duration::from_millis(25), pool.acquire())
                .await
                .is_err();

        drop(first);
        self.in_flight_limit.recovered_after_release = matches!(
            timeout(Duration::from_millis(100), pool.acquire()).await,
            Ok(Ok(_))
        );
        drop(second);
        Ok(())
    }

    pub async fn run_waiter_admission_scenario(&mut self) -> TestResult {
        guard::run_guarded_scenario(self, Self::waiter_admission_scenario).await
    }

    async fn waiter_admission_scenario(&mut self) -> TestResult {
        self.start_server().await?;
        self.connect_pool(ClientPoolConfig::default().pool_size(1).max_waiters(1))
            .await?;
        let pool = Arc::clone(self.pool.as_ref().ok_or("pool missing")?);
        let held_lease = pool.acquire().await?;
        let waiter_pool = Arc::clone(&pool);
        let mut waiter = tokio::spawn(async move { waiter_pool.acquire().await });

        self.blocked_waiter_within_limit = timeout(Duration::from_millis(25), &mut waiter)
            .await
            .is_err();
        self.rejected_waiter_above_limit = matches!(
            timeout(Duration::from_millis(100), pool.acquire()).await,
            Ok(Err(ClientError::PoolSaturated { limit: 1 }))
        );

        drop(held_lease);
        match waiter.await? {
            Ok(waiter_lease) => drop(waiter_lease),
            Err(ClientError::PoolSaturated { .. }) => {
                self.blocked_waiter_within_limit = false;
            }
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    pub async fn run_idle_recycle_scenario(&mut self) -> TestResult {
        guard::run_guarded_scenario(self, Self::idle_recycle_scenario).await
    }

    async fn idle_recycle_scenario(&mut self) -> TestResult {
        tokio::time::pause();
        self.start_server().await?;
        let idle_timeout = Duration::from_millis(50);
        self.connect_pool(
            ClientPoolConfig::default()
                .pool_size(1)
                .idle_timeout(idle_timeout),
        )
        .await?;
        let pool = self.pool.as_ref().ok_or("pool missing")?;

        let lease = pool.acquire().await?;
        let first: Pong = lease.call(&Ping(1)).await?;
        if first != Pong(1) {
            return Err(format!("unexpected first response: {first:?}").into());
        }
        drop(lease);

        tokio::time::advance(idle_timeout + idle_timeout).await;
        tokio::task::yield_now().await;

        let second_lease = pool.acquire().await?;
        let second: Pong = second_lease.call(&Ping(2)).await?;
        if second != Pong(2) {
            return Err(format!("unexpected second response: {second:?}").into());
        }
        self.reconnected_after_idle = true;
        Ok(())
    }

    /// Cancel a pooled call while its first response is still unwritten.
    ///
    /// The server only writes that late response after the client task is
    /// cancelled, so a reused socket would read a reply nobody asked for.
    pub async fn run_cancelled_call_scenario(&mut self) -> TestResult {
        guard::run_guarded_scenario(self, Self::cancelled_call_scenario).await
    }

    async fn cancelled_call_scenario(&mut self) -> TestResult {
        self.start_late_server_and_pool(1).await?;
        let pool = self.pool.as_ref().ok_or("pool missing")?;
        let lease = pool.acquire().await?;
        let server = self.server.as_ref().ok_or("server missing")?;
        guard::cancel_call_after(
            tokio::spawn(async move { lease.call::<Ping, Pong>(&Ping(1)).await }),
            CANCELLATION_GRACE,
            async {
                timeout(CANCELLATION_GRACE, server.wait_for_delayed_first_response()).await?;
                Ok(())
            },
        )
        .await?;

        server.release_delayed_first_response();
        timeout(
            CANCELLATION_GRACE,
            server.wait_for_delayed_first_response_attempt(),
        )
        .await?;

        assert_recovered_call(pool).await?;
        self.cancelled_call_capacity = CancelledCallCapacity::Released;

        Ok(())
    }

    /// Cancel a checked-out call but keep its lease, then use that lease again.
    ///
    /// A second lease on the same slot must also make progress while the
    /// cancelled lease is still alive. Before the protocol-permit guard was
    /// added, the retained lease waited forever on the size-one gate.
    pub async fn run_retained_lease_recovery_scenario(&mut self) -> TestResult {
        guard::run_guarded_scenario(self, Self::retained_lease_recovery_scenario).await
    }

    async fn retained_lease_recovery_scenario(&mut self) -> TestResult {
        self.start_late_server_and_pool(2).await?;
        let pool = self.pool.as_ref().ok_or("pool missing")?;
        let lease = pool.acquire().await?;
        {
            // The block owns the pinned future, so its borrow of the lease
            // ends here and the lease can still be used for the next call.
            // The watchdog keeps a missing delivery signal from hanging the
            // scenario.
            let request = Ping(1);
            let mut call = std::pin::pin!(lease.call::<Ping, Pong>(&request));
            let server = self.server.as_ref().ok_or("server missing")?;
            let delivered: TestResult = timeout(CANCELLATION_GRACE, async {
                tokio::select! {
                    result = &mut call => {
                        return Err(
                            format!("pooled call completed before cancellation: {result:?}")
                                .into(),
                        );
                    }
                    () = server.wait_for_delayed_first_response() => {}
                }
                Ok(())
            })
            .await?;
            delivered?;
        }
        let server = self.server.as_ref().ok_or("server missing")?;
        server.release_delayed_first_response();
        timeout(
            CANCELLATION_GRACE,
            server.wait_for_delayed_first_response_attempt(),
        )
        .await?;

        let same_lease_response: Pong = timeout(CANCELLATION_GRACE, lease.call(&Ping(2))).await??;
        if same_lease_response != Pong(2) {
            return Err(
                format!("unexpected retained-lease response: {same_lease_response:?}").into(),
            );
        }
        self.retained_lease_recovery.same_lease_completed = true;

        // Hold the first lease through the second acquire so the second
        // lease's progress cannot be explained by the first lease dropping.
        let second_lease = timeout(CANCELLATION_GRACE, pool.acquire()).await??;
        let second_response: Pong =
            timeout(CANCELLATION_GRACE, second_lease.call(&Ping(3))).await??;
        if second_response != Pong(3) {
            return Err(format!("unexpected second-lease response: {second_response:?}").into());
        }
        self.retained_lease_recovery.second_lease_completed = true;

        Ok(())
    }

    pub fn warm_reuse_preserved(&self) -> bool {
        self.preamble_callback_count.load(Ordering::SeqCst) == 1
            && self.server.as_ref().is_some_and(|server| {
                server.preamble_count() == 1 && server.connection_count() == 1
            })
    }

    pub fn blocked_third_acquire(&self) -> bool { self.in_flight_limit.blocked_third_acquire }

    pub fn recovered_after_release(&self) -> bool { self.in_flight_limit.recovered_after_release }

    pub fn bounded_waiter_admission_preserved(&self) -> bool {
        self.blocked_waiter_within_limit && self.rejected_waiter_above_limit
    }

    /// Check that cancellation released capacity and forced a fresh socket.
    pub fn reconnected_after_cancelled_call(&self) -> bool {
        self.cancelled_call_capacity == CancelledCallCapacity::Released
            && self.preamble_callback_count.load(Ordering::SeqCst) == 2
            && self.server.as_ref().is_some_and(|server| {
                server.preamble_count() == 2 && server.connection_count() == 2
            })
    }

    /// Check that both leases progressed after the cancellation.
    ///
    /// The cancellation must have replaced the socket exactly once, which the
    /// two preamble handshakes and two physical connections witness.
    pub fn retained_lease_recovered_after_cancellation(&self) -> bool {
        self.retained_lease_recovery.same_lease_completed
            && self.retained_lease_recovery.second_lease_completed
            && self.preamble_callback_count.load(Ordering::SeqCst) == 2
            && self.server.as_ref().is_some_and(|server| {
                server.preamble_count() == 2 && server.connection_count() == 2
            })
    }

    pub fn reconnected_after_idle(&self) -> bool {
        self.reconnected_after_idle
            && self.preamble_callback_count.load(Ordering::SeqCst) == 2
            && self.server.as_ref().is_some_and(|server| {
                server.preamble_count() == 2 && server.connection_count() == 2
            })
    }
}
