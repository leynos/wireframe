//! Cloneable command handle for the persistent client-pool scheduler.
//!
//! A [`SchedulerHandle`] owns only a mailbox sender and the small shared status
//! record every clone needs: the logical-handle identity counter and the
//! lifecycle that decides which typed error a refused acquisition reports. It
//! holds no pool reference and no receiver, so a handle can never keep the
//! scheduler task or the physical slots alive by a cycle.

#[cfg(any(test, feature = "test-support"))]
use std::sync::atomic::AtomicBool;
use std::sync::{
    Arc,
    atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering},
};

use tokio::sync::{mpsc, oneshot};

#[cfg(any(test, feature = "test-support"))]
use super::super::strategy::PoolAcquisitionStrategy;
use super::command::SchedulerCommand;
use crate::{
    client::{
        ClientError,
        pool::{churn::PoolTaskChurnCounts, lease::PooledClientLease},
    },
    serializer::Serializer,
};

/// Process-local identity source for pools that report scheduler failures.
static NEXT_POOL_ID: AtomicU64 = AtomicU64::new(1);

/// Lifecycle of the scheduler task behind one pool.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub(crate) enum SchedulerLifecycle {
    /// The task is accepting commands and may grant leases.
    Running = 0,
    /// The pool closed in an orderly way.
    Closed = 1,
    /// The task terminated abnormally.
    Failed = 2,
}

impl SchedulerLifecycle {
    /// Decode a stored lifecycle, treating unknown values as failure.
    const fn from_raw(raw: u8) -> Self {
        match raw {
            0 => Self::Running,
            1 => Self::Closed,
            _ => Self::Failed,
        }
    }
}

/// State shared by every clone of a [`SchedulerHandle`].
///
/// This record must stay free of senders, receivers, and pool references:
/// anything rooted here is reachable from every handle and would become a
/// shutdown cycle.
pub(crate) struct SchedulerStatus {
    /// Monotonic source of logical-session identities.
    next_handle_id: AtomicU64,
    /// Current lifecycle, stored as a [`SchedulerLifecycle`] discriminant.
    lifecycle: AtomicU8,
    /// Actor-routed acquisitions that have not yet completed.
    ///
    /// Invariant: a caller-side immediate grant is only made when this is zero
    /// before the probe and still zero when the probe is re-checked. Every
    /// actor-routed acquisition increments it before its lifecycle check and
    /// mailbox send, and decrements it when its reply arrives, its send fails,
    /// or its future is dropped.
    ///
    /// Both the guard's increments and the fast path's loads use `SeqCst`, so
    /// the pre-check, the probe, and the post-probe re-check form one total
    /// order with every increment. A grant that passes the re-check therefore
    /// linearizes before any actor-routed acquisition whose increment follows
    /// it, and cannot overtake a waiter that was already counted.
    pending_acquisitions: AtomicUsize,
    /// Task-churn counters scoped to this pool.
    churn: Arc<PoolTaskChurnCounts>,
    /// Process-local identifier used for structured failure logging.
    pool_id: u64,
    /// Test-support selector between the actor-only and fast-path routes.
    ///
    /// Only read when the crate is built for tests or with `test-support`;
    /// a production build has no runtime branch on it.
    #[cfg(any(test, feature = "test-support"))]
    acquisition_strategy: AtomicBool,
}

impl SchedulerStatus {
    /// Create running status for one newly spawned pool scheduler.
    pub(crate) fn new(churn: Arc<PoolTaskChurnCounts>) -> Self {
        Self {
            next_handle_id: AtomicU64::new(1),
            lifecycle: AtomicU8::new(SchedulerLifecycle::Running as u8),
            pending_acquisitions: AtomicUsize::new(0),
            churn,
            pool_id: NEXT_POOL_ID.fetch_add(1, Ordering::Relaxed),
            #[cfg(any(test, feature = "test-support"))]
            acquisition_strategy: AtomicBool::new(true),
        }
    }

    /// Count actor-routed acquisitions that have not completed yet.
    pub(crate) fn pending_acquisitions(&self) -> usize {
        self.pending_acquisitions.load(Ordering::SeqCst)
    }

    /// Start counting one actor-routed acquisition.
    ///
    /// The returned guard decrements the count when it is dropped, which covers
    /// a completed reply, a failed send, and a cancelled acquisition future.
    pub(crate) fn begin_acquisition(self: &Arc<Self>) -> PendingAcquisition {
        self.pending_acquisitions.fetch_add(1, Ordering::SeqCst);
        PendingAcquisition {
            status: Arc::clone(self),
        }
    }

    /// Read the test-support acquisition strategy.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn acquisition_strategy(&self) -> PoolAcquisitionStrategy {
        if self.acquisition_strategy.load(Ordering::SeqCst) {
            PoolAcquisitionStrategy::CallerFastPath
        } else {
            PoolAcquisitionStrategy::ActorOnly
        }
    }

    /// Select the acquisition route used by handles sharing this status.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_acquisition_strategy(&self, strategy: PoolAcquisitionStrategy) {
        let uses_fast_path = matches!(strategy, PoolAcquisitionStrategy::CallerFastPath);
        self.acquisition_strategy
            .store(uses_fast_path, Ordering::SeqCst);
    }

    /// Allocate the next logical-handle identity.
    pub(crate) fn allocate_handle_id(&self) -> u64 {
        self.next_handle_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Read the current lifecycle.
    pub(crate) fn lifecycle(&self) -> SchedulerLifecycle {
        SchedulerLifecycle::from_raw(self.lifecycle.load(Ordering::Acquire))
    }

    /// Report whether the scheduler still accepts acquisitions.
    pub(crate) fn is_running(&self) -> bool { self.lifecycle() == SchedulerLifecycle::Running }

    /// Publish an orderly closure without overwriting an earlier failure.
    pub(crate) fn mark_closed(&self) {
        // A failed exchange means another observer already recorded a terminal
        // state; the earlier state wins, so the rejection is intentional. The
        // previous value is recorded only to make that intent explicit.
        let _previous_state = self.lifecycle.compare_exchange(
            SchedulerLifecycle::Running as u8,
            SchedulerLifecycle::Closed as u8,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }

    /// Publish an abnormal termination. A failure is final.
    pub(crate) fn mark_failed(&self) {
        self.lifecycle
            .store(SchedulerLifecycle::Failed as u8, Ordering::Release);
    }

    /// Typed error describing why a refused acquisition cannot proceed.
    pub(crate) fn close_error(&self) -> ClientError {
        match self.lifecycle() {
            SchedulerLifecycle::Failed => ClientError::scheduler_failed(),
            SchedulerLifecycle::Running | SchedulerLifecycle::Closed => ClientError::pool_closed(),
        }
    }

    /// Counters describing this pool's scheduler activity.
    pub(crate) fn churn(&self) -> &PoolTaskChurnCounts { &self.churn }

    /// Process-local pool identifier, used for structured failure logging.
    pub(crate) const fn pool_id(&self) -> u64 { self.pool_id }
}

/// Counts one actor-routed acquisition for as long as its future is alive.
///
/// The guard owns a clone of the status so it can outlive a borrowed handle;
/// the clone is a cheap atomic increment and does not create an ownership
/// cycle, because the status holds no sender, receiver, or pool reference.
pub(crate) struct PendingAcquisition {
    /// Shared status whose counter this guard holds.
    status: Arc<SchedulerStatus>,
}

impl Drop for PendingAcquisition {
    fn drop(&mut self) {
        self.status
            .pending_acquisitions
            .fetch_sub(1, Ordering::SeqCst);
    }
}

/// Cloneable handle used by pool owners and logical sessions to reach the task.
pub(crate) struct SchedulerHandle<S, P, C>
where
    S: Serializer + Clone + Send + Sync + 'static,
    P: bincode::Encode + Clone + Send + Sync + 'static,
    C: Send + 'static,
{
    /// Mailbox sender; dropping the last clone ends the task.
    sender: mpsc::UnboundedSender<SchedulerCommand<S, P, C>>,
    /// Lifecycle and identity state shared with every clone.
    status: Arc<SchedulerStatus>,
}

impl<S, P, C> Clone for SchedulerHandle<S, P, C>
where
    S: Serializer + Clone + Send + Sync + 'static,
    P: bincode::Encode + Clone + Send + Sync + 'static,
    C: Send + 'static,
{
    fn clone(&self) -> Self {
        Self {
            sender: self.sender.clone(),
            status: Arc::clone(&self.status),
        }
    }
}

impl<S, P, C> SchedulerHandle<S, P, C>
where
    S: Serializer + Clone + Send + Sync + 'static,
    P: bincode::Encode + Clone + Send + Sync + 'static,
    C: Send + 'static,
{
    /// Build a handle around a mailbox and its shared status.
    pub(crate) const fn new(
        sender: mpsc::UnboundedSender<SchedulerCommand<S, P, C>>,
        status: Arc<SchedulerStatus>,
    ) -> Self {
        Self { sender, status }
    }

    /// Allocate a logical-handle identity without touching the task.
    pub(crate) fn allocate_handle_id(&self) -> u64 { self.status.allocate_handle_id() }

    /// Queue an acquisition and await its lease or typed refusal.
    ///
    /// A send or reply failure means the task is gone; the status record, not
    /// the channel error, decides whether that was a closure or a failure.
    ///
    /// The pending guard is created before the lifecycle check and the send, so
    /// a caller-side immediate grant that probes concurrently observes a
    /// non-zero count and defers rather than overtaking this request. The guard
    /// drops with the future, which also covers cancellation.
    pub(crate) async fn acquire(
        &self,
        handle_id: u64,
    ) -> Result<PooledClientLease<S, P, C>, ClientError> {
        let _pending = self.status.begin_acquisition();
        if !self.status.is_running() {
            return Err(self.status.close_error());
        }

        let (reply, receiver) = oneshot::channel();
        if self
            .sender
            .send(SchedulerCommand::Acquire { handle_id, reply })
            .is_err()
        {
            return Err(self.status.close_error());
        }
        receiver.await.map_err(|_| self.status.close_error())?
    }

    /// Ask the task to forget a logical session.
    ///
    /// Non-blocking and harmless after shutdown: a closed mailbox already
    /// implies the task has no waiter left to clean up.
    pub(crate) fn deregister(&self, handle_id: u64) {
        // A closed mailbox already implies the task has no waiter left to
        // clean up, so the send failure needs no recovery.
        #[cfg(any(test, feature = "test-support"))]
        self.status.churn().record_handle_deregistration();
        drop(
            self.sender
                .send(SchedulerCommand::DeregisterHandle { handle_id }),
        );
    }

    /// Publish an orderly closure before the mailbox is dropped.
    pub(crate) fn mark_closed(&self) { self.status.mark_closed(); }

    /// Clone the pool's task-churn counters for an observer.
    pub(crate) fn churn(&self) -> Arc<PoolTaskChurnCounts> { Arc::clone(&self.status.churn) }

    /// Count actor-routed acquisitions that are in flight or queued.
    pub(crate) fn pending_acquisitions(&self) -> usize { self.status.pending_acquisitions() }

    /// Report whether the scheduler still accepts acquisitions.
    pub(crate) fn is_running(&self) -> bool { self.status.is_running() }

    /// Count one successful caller-side immediate grant.
    pub(crate) fn record_immediate_grant(&self) { self.status.churn().record_immediate_grant(); }

    /// Start counting one actor-routed acquisition without sending a command.
    ///
    /// Exposed to tests so a deterministic model can represent a competing
    /// slow acquisition without running a second scheduler task.
    #[cfg(test)]
    pub(crate) fn begin_acquisition(&self) -> PendingAcquisition { self.status.begin_acquisition() }

    /// Report whether handles should try the caller-side immediate grant.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn uses_caller_fast_path(&self) -> bool {
        self.status.acquisition_strategy() == PoolAcquisitionStrategy::CallerFastPath
    }

    /// Select the acquisition route for this pool's handles.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_acquisition_strategy(&self, strategy: PoolAcquisitionStrategy) {
        self.status.set_acquisition_strategy(strategy);
    }

    /// Inject a scheduler panic so tests can observe failure propagation.
    #[cfg(test)]
    pub(crate) fn panic_for_test(&self) { drop(self.sender.send(SchedulerCommand::PanicForTest)); }

    /// Publish an abnormal lifecycle without stopping the actor.
    ///
    /// Used by the deterministic gate model to prove the fast path refuses a
    /// failed scheduler; production code reaches this state only by unwinding.
    #[cfg(test)]
    pub(crate) fn mark_failed_for_test(&self) { self.status.mark_failed(); }
}
