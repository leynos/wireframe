//! Owned contender tasks with abort-and-await cleanup.
//!
//! A contended burst that fails its capacity witness leaves contenders parked
//! with no release coming. Dropping the handles would detach those tasks, and
//! they would then compete for capacity in the *next* burst. [`Contenders`]
//! mirrors [`ServerTaskGuard`](wireframe::test_helpers::ServerTaskGuard)'s
//! contract for a collection: each task is awaited once, a join error aborts and
//! awaits the rest, and dropping the value aborts whatever has not been reaped.

use std::{
    sync::{
        Arc,
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use tokio::{sync::Barrier, task::JoinHandle};
use wireframe::client::{ClientError, PoolTaskChurnObserver};

use super::{acquire_round, phase::TestPool};
use crate::runtime_ownership_benchmarks::client_pool_benchmark_support::workload::PoolWorkload;

/// Counts contenders that are still alive and rounds that completed.
///
/// Shared by the spawned tasks and a test, so a test can prove that cleanup
/// waited for every task rather than merely assuming the capacity probe would
/// notice a survivor.
#[derive(Clone, Debug, Default)]
pub(crate) struct ContenderWitness {
    /// Tasks whose future has not yet been dropped.
    live: Arc<AtomicUsize>,
    /// Acquisition rounds that returned, whether they succeeded or failed.
    completed: Arc<AtomicUsize>,
}

impl ContenderWitness {
    /// Start an empty witness for one burst.
    pub(crate) fn new() -> Self { Self::default() }

    /// Number of contender tasks that have not yet finished or been aborted.
    #[cfg(test)]
    pub(crate) fn live(&self) -> usize { self.live.load(Ordering::SeqCst) }

    /// Acquisition rounds that returned across every contender.
    #[cfg(test)]
    pub(crate) fn completed(&self) -> usize { self.completed.load(Ordering::SeqCst) }

    /// Count one task that is about to be spawned.
    fn begin_task(&self) -> LiveContender {
        self.live.fetch_add(1, Ordering::SeqCst);
        LiveContender(Arc::clone(&self.live))
    }

    /// Count one acquisition round that has ended.
    fn record_completion(&self) { self.completed.fetch_add(1, Ordering::SeqCst); }
}

/// Decrements the live counter when a contender task ends or is dropped.
struct LiveContender(Arc<AtomicUsize>);

impl Drop for LiveContender {
    fn drop(&mut self) { self.0.fetch_sub(1, Ordering::SeqCst); }
}

/// Owned contender tasks, with abort-and-await cleanup on every failure path.
pub(crate) struct Contenders {
    /// Tasks in spawn order; `next` is the first not yet awaited.
    tasks: Vec<JoinHandle<()>>,
    /// Index of the next task to await.
    next: usize,
    /// Shared counter of leases granted by every contender.
    granted: Arc<AtomicUsize>,
    /// Shared refusal messages, checked early by the wait witness.
    failures: Arc<Mutex<Vec<String>>>,
    /// Number of contenders spawned, used in failure reports.
    spawned: usize,
}

impl Contenders {
    /// Spawn one contender per caller, released together by a start barrier.
    ///
    /// Each contender acquires and immediately drops `rounds_per_contender`
    /// leases. The tasks are not awaited until the caller calls [`Self::join`],
    /// which is what lets the blocked phase park its contenders first.
    pub(crate) fn spawn(
        pool: &TestPool,
        contenders: usize,
        rounds_per_contender: usize,
        witness: &ContenderWitness,
    ) -> Self {
        let barrier = Arc::new(Barrier::new(contenders));
        let granted = Arc::new(AtomicUsize::new(0));
        let failures = Arc::new(Mutex::new(Vec::<String>::new()));

        let mut tasks = Vec::with_capacity(contenders);
        for _ in 0..contenders {
            let mut handle = pool.handle();
            // Each contender needs its own `Arc` clone; the originals stay
            // alive so nothing is dropped while others are still starting.
            let contender_barrier = Arc::clone(&barrier);
            let contender_granted = Arc::clone(&granted);
            let contender_failures = Arc::clone(&failures);
            let live = witness.begin_task();
            let contender_witness = witness.clone();
            tasks.push(tokio::spawn(async move {
                // Dropping this guard at task end (including an abort) is what
                // makes the live count a termination witness.
                let _live = live;
                contender_barrier.wait().await;
                let outcome = acquire_round(&mut handle, rounds_per_contender).await;
                contender_witness.record_completion();
                record_contender_result(&contender_granted, &contender_failures, outcome);
            }));
        }

        Self {
            tasks,
            next: 0,
            granted,
            failures,
            spawned: contenders,
        }
    }

    /// Refusal messages recorded so far.
    pub(crate) fn failures(&self) -> &Mutex<Vec<String>> { &self.failures }

    /// Wait for every contender, aborting the rest if one panicked.
    pub(crate) async fn join(&mut self) -> Result<u64, String> {
        while let Some(task) = self.tasks.get_mut(self.next) {
            // Store the result before advancing. If the burst timeout drops
            // this future during the await, `next` still names the pending
            // task, so `Drop` aborts it instead of detaching it.
            let result = task.await;
            self.next = self.next.saturating_add(1);
            if let Err(error) = result
                // A cancelled task here can only be one a previous abort
                // already reported; a panic means the burst cannot be trusted.
                && !error.is_cancelled()
            {
                self.abort_remaining().await;
                return Err(format!("contended contender panicked: {error}"));
            }
        }
        if let Some(message) = self.recorded_failures() {
            return Err(message);
        }
        Ok(u64::try_from(self.granted.load(Ordering::SeqCst)).unwrap_or(u64::MAX))
    }

    /// Abort every contender that has not been awaited, then await it.
    ///
    /// Recorded refusals are reported separately by [`Self::recorded_failures`];
    /// this result is only an error if termination itself could not be proven.
    pub(crate) async fn abort_and_join(&mut self) -> Result<u64, String> {
        self.abort_remaining().await;
        Ok(u64::try_from(self.granted.load(Ordering::SeqCst)).unwrap_or(u64::MAX))
    }

    /// Recorded refusal or panic messages, if any.
    pub(crate) fn recorded_failures(&self) -> Option<String> {
        let errors = {
            let guard = match self.failures.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard.clone()
        };
        errors.first().map(|first| {
            format!(
                "{} of {} contenders failed; first: {first}",
                errors.len(),
                self.spawned
            )
        })
    }

    /// Abort and await each remaining task exactly once.
    async fn abort_remaining(&mut self) {
        while let Some(task) = self.tasks.get_mut(self.next) {
            task.abort();
            // Awaiting the abort is what makes "no contender survives" a fact:
            // `abort` only marks the task.
            let result = task.await;
            if let Err(error) = result
                && !error.is_cancelled()
            {
                push_failure_message(
                    &self.failures,
                    format!("contended contender panicked: {error}"),
                );
            }
            // Advance after the await, matching `join`: a cancelled await must
            // leave the task covered by `Drop` rather than skipped.
            self.next = self.next.saturating_add(1);
        }
    }
}

impl Drop for Contenders {
    /// Abort any task that was never awaited.
    ///
    /// This is the cancellation fallback when the burst future itself is
    /// dropped, such as when the overall burst timeout fires.
    fn drop(&mut self) {
        for task in self.tasks.iter().skip(self.next) {
            task.abort();
        }
    }
}

/// Fold one contender's outcome into the shared grant and failure records.
fn record_contender_result(
    granted: &AtomicUsize,
    failures: &Mutex<Vec<String>>,
    outcome: Result<u64, ClientError>,
) {
    match outcome {
        Ok(count) => {
            granted.fetch_add(
                usize::try_from(count).unwrap_or(usize::MAX),
                Ordering::SeqCst,
            );
        }
        Err(error) => push_failure(failures, &error),
    }
}

/// Record one contender's acquisition failure without losing the others.
fn push_failure(failures: &Mutex<Vec<String>>, error: &ClientError) {
    let mut guard = match failures.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    guard.push(error.to_string());
}

/// Record one non-cancellation join failure for the burst report.
fn push_failure_message(failures: &Mutex<Vec<String>>, message: String) {
    let mut guard = match failures.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    guard.push(message);
}

/// How long cleanup may take to abort and await the contenders.
///
/// Aborting marks a task; awaiting its join handle is what proves the task has
/// actually stopped. The bound turns a task that ignores cancellation into a
/// reported error rather than a second hang inside cleanup.
pub(super) const CONTENDER_CLEANUP_TIMEOUT: Duration = Duration::from_secs(5);

/// Contenders for one burst, kept outside the burst future.
///
/// The future borrows this record, so a timeout that drops the future leaves
/// the contenders available for [`abort_and_join_contenders`].
pub(crate) struct BurstContenders {
    /// Tasks currently registered for the burst, if it has spawned any.
    pub(super) contenders: Option<Contenders>,
    /// Shared liveness and completion counters for those tasks.
    pub(super) witness: ContenderWitness,
    /// Test-only artificial delay before cleanup starts.
    #[cfg(test)]
    pub(super) cleanup_delay: Option<Duration>,
    /// Test-only switch that parks the burst after it spawns contenders.
    #[cfg(test)]
    pub(super) hang_after_spawn: bool,
}

impl BurstContenders {
    /// Start an empty record sharing `witness`'s counters.
    pub(super) fn new(witness: &ContenderWitness) -> Self {
        Self {
            contenders: None,
            witness: witness.clone(),
            #[cfg(test)]
            cleanup_delay: None,
            #[cfg(test)]
            hang_after_spawn: false,
        }
    }

    /// Build an empty record for a test that spawns contenders itself.
    #[cfg(test)]
    pub(crate) fn for_test(witness: &ContenderWitness) -> Self { Self::new(witness) }

    /// Delay cleanup by `delay` so a test can force the cleanup timeout.
    #[cfg(test)]
    pub(crate) const fn set_cleanup_delay(&mut self, delay: Duration) {
        self.cleanup_delay = Some(delay);
    }

    /// Spawn contenders into this record, as the burst does.
    #[cfg(test)]
    pub(crate) fn spawn_for_test(
        &mut self,
        pool: &TestPool,
        contenders: usize,
        rounds_per_contender: usize,
    ) {
        self.contenders = Some(Contenders::spawn(
            pool,
            contenders,
            rounds_per_contender,
            &self.witness,
        ));
    }
}

/// Abort and await every contender still registered in the burst record.
///
/// The record keeps its handles until the join completes. A cancellation or
/// timeout therefore leaves them available for a later retry, or for `Drop` to
/// abort if the caller stops sampling.
pub(crate) async fn abort_and_join_contenders(
    contenders: &mut BurstContenders,
) -> Result<Option<String>, String> {
    let delay = {
        #[cfg(test)]
        {
            contenders.cleanup_delay
        }
        #[cfg(not(test))]
        {
            None
        }
    };
    let outcome = {
        let Some(owned) = contenders.contenders.as_mut() else {
            return Ok(None);
        };
        let cleanup = async {
            if let Some(cleanup_delay) = delay {
                tokio::time::sleep(cleanup_delay).await;
            }
            owned.abort_and_join().await
        };
        tokio::time::timeout(CONTENDER_CLEANUP_TIMEOUT, cleanup).await
    };
    match outcome {
        Ok(Ok(_)) => {
            let recorded = contenders
                .contenders
                .as_ref()
                .and_then(Contenders::recorded_failures);
            contenders.contenders = None;
            Ok(recorded)
        }
        Ok(Err(error)) => Err(format!("contender cleanup failed: {error}")),
        Err(_) => Err(format!(
            "contender cleanup did not finish within {CONTENDER_CLEANUP_TIMEOUT:?}"
        )),
    }
}

/// Failure of a bounded contended burst.
#[derive(Debug)]
pub enum BurstError {
    /// The burst failed, but its contenders were reaped; sampling can continue.
    Burst(String),
    /// Contender cleanup could not prove termination; sampling must stop.
    Cleanup(String),
}

impl std::fmt::Display for BurstError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Burst(message) | Self::Cleanup(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for BurstError {}

/// Workload, pool, and observer for one bounded burst.
pub(super) struct BurstTarget<'a> {
    /// Workload whose pool size and contenders define the burst.
    pub(super) workload: PoolWorkload,
    /// Pool the burst runs against.
    pub(super) pool: &'a TestPool,
    /// Observer used for the capacity-wait witness.
    pub(super) observer: &'a PoolTaskChurnObserver,
}
