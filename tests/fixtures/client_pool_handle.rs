//! `ClientPoolHandleWorld` fixture for `PoolHandle` behavioural scenarios.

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

use rstest::fixture;
use tokio::{sync::Mutex, time::timeout};
use wireframe::{
    client::{ClientPoolConfig, PoolFairnessPolicy},
    test_helpers::{
        Ping,
        Pong,
        PoolTestServer,
        TestClientPool,
        acquire_and_record,
        build_pooled_client,
    },
};
pub use wireframe_testing::TestResult;

use crate::pool_scenario_guard as guard;

pub struct ClientPoolHandleWorld {
    pool: Option<TestClientPool>,
    server: Option<PoolTestServer>,
    preamble_callback_count: Arc<AtomicUsize>,
    grant_order: Vec<String>,
    blocked_waiter: bool,
    waiter_recovered: bool,
    warm_reuse_then_recycle: bool,
}

impl Default for ClientPoolHandleWorld {
    fn default() -> Self {
        Self {
            pool: None,
            server: None,
            preamble_callback_count: Arc::new(AtomicUsize::new(0)),
            grant_order: Vec::new(),
            blocked_waiter: false,
            waiter_recovered: false,
            warm_reuse_then_recycle: false,
        }
    }
}

#[rustfmt::skip]
#[fixture]
pub fn client_pool_handle_world() -> ClientPoolHandleWorld {
    ClientPoolHandleWorld::default()
}

impl guard::HasPoolServer for ClientPoolHandleWorld {
    fn server_mut(&mut self) -> &mut Option<PoolTestServer> { &mut self.server }
}

impl ClientPoolHandleWorld {
    async fn connect_handle_pool(&mut self, fairness_policy: PoolFairnessPolicy) -> TestResult {
        self.start_server().await?;
        self.connect_pool(
            ClientPoolConfig::default()
                .pool_size(1)
                .fairness_policy(fairness_policy),
        )
        .await
    }

    async fn record_grants(&mut self, grants: Arc<Mutex<Vec<&'static str>>>) -> TestResult {
        self.grant_order = grants
            .lock()
            .await
            .iter()
            .map(ToString::to_string)
            .collect();
        Ok(())
    }

    async fn start_server(&mut self) -> TestResult {
        guard::replace_pool_server(&mut self.server, PoolTestServer::start().await?).await
    }

    async fn connect_pool(&mut self, config: ClientPoolConfig) -> TestResult {
        let addr = self.server.as_ref().ok_or("server missing")?.addr;
        let pool = build_pooled_client(addr, config, self.preamble_callback_count.clone()).await?;
        self.pool = Some(pool);
        Ok(())
    }

    fn pool_preamble_count_is(&self, expected: usize) -> bool {
        self.preamble_callback_count.load(Ordering::SeqCst) == expected
    }

    fn server_state_matches(&self, preamble_count: usize, connection_count: usize) -> bool {
        self.server.as_ref().is_some_and(|s| {
            s.preamble_count() == preamble_count && s.connection_count() == connection_count
        })
    }

    pub async fn run_round_robin_scenario(&mut self) -> TestResult {
        guard::run_guarded_scenario(self, Self::round_robin_scenario).await
    }

    async fn round_robin_scenario(&mut self) -> TestResult {
        self.connect_handle_pool(PoolFairnessPolicy::RoundRobin)
            .await?;
        let pool = self.pool.as_ref().ok_or("pool missing")?;
        let grants = Arc::new(Mutex::new(Vec::new()));

        let left = tokio::spawn(acquire_and_record(
            pool.handle(),
            "session-a",
            3,
            Arc::clone(&grants),
        ));
        let right = tokio::spawn(acquire_and_record(
            pool.handle(),
            "session-b",
            3,
            Arc::clone(&grants),
        ));
        left.await??;
        right.await??;
        self.record_grants(grants).await
    }

    pub async fn run_fifo_scenario(&mut self) -> TestResult {
        guard::run_guarded_scenario(self, Self::fifo_scenario).await
    }

    async fn fifo_scenario(&mut self) -> TestResult {
        self.connect_handle_pool(PoolFairnessPolicy::Fifo).await?;
        let pool = self.pool.as_ref().ok_or("pool missing")?;
        let blocker = pool.acquire().await?;
        let grants = Arc::new(Mutex::new(Vec::new()));
        let (first, second, third) = spawn_fifo_waiters(pool, Arc::clone(&grants)).await;

        drop(blocker);
        first.await??;
        second.await??;
        third.await??;
        self.record_grants(grants).await
    }

    pub async fn run_back_pressure_scenario(&mut self) -> TestResult {
        guard::run_guarded_scenario(self, Self::back_pressure_scenario).await
    }

    async fn back_pressure_scenario(&mut self) -> TestResult {
        self.start_server().await?;
        self.connect_pool(ClientPoolConfig::default().pool_size(1))
            .await?;
        let pool = self.pool.as_ref().ok_or("pool missing")?;
        let mut first = pool.handle();
        let mut second = pool.handle();

        let held_lease = first.acquire().await?;
        self.blocked_waiter = timeout(Duration::from_millis(25), second.acquire())
            .await
            .is_err();

        drop(held_lease);
        self.waiter_recovered = matches!(
            timeout(Duration::from_millis(100), second.acquire()).await,
            Ok(Ok(_))
        );
        Ok(())
    }

    /// Queue one session, release the held lease, and race a new caller.
    ///
    /// The capacity-wait counter is the admission acknowledgement: the waiter
    /// is provably queued before the lease is released, so the newcomer's
    /// arrival is the only thing the test has to race. The newcomer starts
    /// without a yield, which puts its probe inside the window where the
    /// post-probe re-check must reject it.
    pub async fn run_waiter_priority_scenario(
        &mut self,
        fairness_policy: PoolFairnessPolicy,
    ) -> TestResult {
        guard::run_guarded_scenario(self, async move |world| {
            world.waiter_priority_scenario(fairness_policy).await
        })
        .await
    }

    async fn waiter_priority_scenario(
        &mut self,
        fairness_policy: PoolFairnessPolicy,
    ) -> TestResult {
        self.start_server().await?;
        self.connect_pool(
            ClientPoolConfig::default()
                .pool_size(1)
                .max_in_flight_per_socket(1)
                .fairness_policy(fairness_policy),
        )
        .await?;
        let pool = self.pool.as_ref().ok_or("pool missing")?;
        let observer = pool.task_churn_observer();
        let grants = Arc::new(Mutex::new(Vec::new()));

        let mut blocker = pool.handle();
        let held = blocker.acquire().await?;
        // Snapshot after the untracked blocker acquisition, so the witness
        // counts only the waits the queued waiter forces.
        let waits_before = observer.snapshot().capacity_waits;
        let waiter = tokio::spawn(acquire_and_record(
            pool.handle(),
            "waiter",
            1,
            Arc::clone(&grants),
        ));
        wait_for_more_capacity_waits(pool, waits_before).await?;

        drop(held);
        acquire_as_newcomer(pool, Arc::clone(&grants)).await?;
        waiter.await??;
        self.record_grants(grants).await
    }

    pub async fn run_warm_reuse_then_idle_recycle_scenario(&mut self) -> TestResult {
        guard::run_guarded_scenario(self, Self::warm_reuse_then_idle_recycle_scenario).await
    }

    async fn warm_reuse_then_idle_recycle_scenario(&mut self) -> TestResult {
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
        let mut handle = pool.handle();

        let first: Pong = handle.call(&Ping(1)).await?;
        let second: Pong = handle.call(&Ping(2)).await?;
        if first != Pong(1) || second != Pong(2) {
            return Err("unexpected warm reuse response sequence".into());
        }
        let warm_reuse_preserved =
            self.pool_preamble_count_is(1) && self.server_state_matches(1, 1);

        tokio::time::advance(idle_timeout + idle_timeout).await;
        tokio::task::yield_now().await;

        let third: Pong = handle.call(&Ping(3)).await?;
        self.warm_reuse_then_recycle = third == Pong(3)
            && warm_reuse_preserved
            && self.pool_preamble_count_is(2)
            && self.server_state_matches(2, 2);
        Ok(())
    }

    pub fn sessions_alternate_fairly(&self) -> bool {
        if self.grant_order.len() != 6 {
            return false;
        }

        let first = self.grant_order.first();
        let second = self.grant_order.get(1);

        if first == second {
            return false;
        }

        for (i, grant) in self.grant_order.iter().enumerate() {
            let expected = if i & 1 == 0 { first } else { second };
            if Some(grant) != expected {
                return false;
            }
        }

        true
    }

    pub fn fifo_order_preserved(&self) -> bool { self.grant_order == ["first", "second", "third"] }

    pub fn waiter_priority_preserved(&self) -> bool { self.grant_order == ["waiter", "newcomer"] }

    pub fn back_pressure_preserved(&self) -> bool { self.blocked_waiter && self.waiter_recovered }

    pub fn warm_reuse_then_recycle_preserved(&self) -> bool { self.warm_reuse_then_recycle }
}

/// Yield until the pool records one more capacity wait than `waits_before`.
///
/// The counter is the admission acknowledgement: it proves the waiter's
/// command reached the actor and parked, rather than assuming a spawn or a
/// sleep made that likely.
async fn wait_for_more_capacity_waits(pool: &TestClientPool, waits_before: u64) -> TestResult {
    let observer = pool.task_churn_observer();
    timeout(Duration::from_secs(1), async {
        while observer.snapshot().capacity_waits <= waits_before {
            tokio::task::yield_now().await;
        }
    })
    .await
    .map_err(|_| "the waiter never reached the capacity queue")?;
    Ok(())
}

/// Poll a future once, returning its first result without yielding.
///
/// Spawning a task does not poll it synchronously, so a scenario that needs a
/// new acquisition to have attempted admission before another task can be
/// served polls it here instead of relying on scheduler order.
async fn poll_once<F: Future>(mut future: Pin<&mut F>) -> Poll<F::Output> {
    std::future::poll_fn(|cx| Poll::Ready(future.as_mut().poll(cx))).await
}

/// Acquire as a newcomer that must queue behind the pending waiter.
///
/// The first poll happens before the actor can serve the waiter, so an
/// immediate grant returns `Ready` and fails the scenario. A correct enqueue
/// returns `Pending`; awaiting the future then completes after the waiter has
/// been served and released.
async fn acquire_as_newcomer(
    pool: &TestClientPool,
    grants: Arc<Mutex<Vec<&'static str>>>,
) -> TestResult {
    let mut handle = pool.handle();
    let mut newcomer = std::pin::pin!(handle.acquire());
    if poll_once(newcomer.as_mut()).await.is_ready() {
        return Err(
            "the newcomer granted immediately instead of queueing behind the waiter".into(),
        );
    }
    let lease = newcomer.await?;
    grants.lock().await.push("newcomer");
    drop(lease);
    Ok(())
}

async fn spawn_fifo_waiters(
    pool: &TestClientPool,
    grants: Arc<Mutex<Vec<&'static str>>>,
) -> (
    tokio::task::JoinHandle<Result<(), wireframe::client::ClientError>>,
    tokio::task::JoinHandle<Result<(), wireframe::client::ClientError>>,
    tokio::task::JoinHandle<Result<(), wireframe::client::ClientError>>,
) {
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
    let third = tokio::spawn(acquire_and_record(pool.handle(), "third", 1, grants));
    tokio::task::yield_now().await;
    (first, second, third)
}
