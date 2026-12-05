//! Owned contender tasks with abort-and-await cleanup.
//!
//! A contended burst that fails its capacity witness leaves contenders parked
//! with no release coming. Dropping the handles would detach those tasks, and
//! they would then compete for capacity in the *next* burst. [`Contenders`]
//! mirrors [`ServerTaskGuard`](wireframe::test_helpers::ServerTaskGuard)'s
//! contract for a collection: each task is awaited once, a join error aborts and
//! awaits the rest, and dropping the value aborts whatever has not been reaped.

use std::sync::{
    Arc,
    Mutex,
    atomic::{AtomicUsize, Ordering},
};

use tokio::{sync::Barrier, task::JoinHandle};
use wireframe::client::ClientError;

use super::{acquire_round, phase::TestPool};

/// Owned contender tasks, with abort-and-await cleanup on every failure path.
pub(super) struct Contenders {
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
    pub(super) fn spawn(pool: &TestPool, contenders: usize, rounds_per_contender: usize) -> Self {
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
            tasks.push(tokio::spawn(async move {
                contender_barrier.wait().await;
                let outcome = acquire_round(&mut handle, rounds_per_contender).await;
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
    pub(super) fn failures(&self) -> &Mutex<Vec<String>> { &self.failures }

    /// Wait for every contender, aborting the rest if one panicked.
    pub(super) async fn join(&mut self) -> Result<u64, String> {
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
        collect_failures(&self.failures, self.spawned)?;
        Ok(u64::try_from(self.granted.load(Ordering::SeqCst)).unwrap_or(u64::MAX))
    }

    /// Abort every contender that has not been awaited, then await it.
    pub(super) async fn abort_and_join(&mut self) -> Result<u64, String> {
        self.abort_remaining().await;
        collect_failures(&self.failures, self.spawned)?;
        Ok(u64::try_from(self.granted.load(Ordering::SeqCst)).unwrap_or(u64::MAX))
    }

    /// Abort and await each remaining task exactly once.
    async fn abort_remaining(&mut self) {
        while let Some(task) = self.tasks.get_mut(self.next) {
            task.abort();
            // Awaiting the abort is what makes "no contender survives" a fact:
            // `abort` only marks the task.
            let _aborted = task.await;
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

/// Turn accumulated contender failures into one reportable error.
///
/// Every contender's failure is kept, not just the first, because the spurious
/// `disconnected` this path is known to produce arrives in ones and twos and the
/// count is the difference between a flake and a systematic break. The report
/// names the first message so the error text stays greppable.
fn collect_failures(failures: &Mutex<Vec<String>>, contenders: usize) -> Result<(), String> {
    let errors = {
        let guard = match failures.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.clone()
    };
    if let Some(first) = errors.first() {
        return Err(format!(
            "{} of {contenders} contenders failed; first: {first}",
            errors.len()
        ));
    }
    Ok(())
}
