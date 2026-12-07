//! Logical-session handle API for fair pooled acquisition.

use std::sync::{Arc, Weak};

use super::{core::PoolCore, lease::PooledClientLease, scheduler::SchedulerHandle};
use crate::{
    client::ClientError,
    message::{DecodeWith, EncodeWith},
    serializer::Serializer,
};

/// Result of one caller-side immediate probe.
///
/// The strong core reference is kept for the probe's lifetime, so the slots
/// cannot disappear between taking a permit and re-checking it. It is dropped
/// with the probe (or moved into the lease) and is never stored on the handle.
type ImmediateProbe<S, P, C> = (Arc<PoolCore<S, P, C>>, super::core::SlotPermit);

/// Stable logical-session identity for fair pooled acquisition.
///
/// A `PoolHandle` lets one caller participate in the pool's fairness policy
/// over time. It is the preferred API when a logical session repeatedly
/// acquires pooled leases and you want the scheduler to account for that
/// identity explicitly.
///
/// # Examples
///
/// ```no_run
/// # use std::net::SocketAddr;
/// use wireframe::client::{ClientPoolConfig, PoolHandle, WireframeClient};
///
/// # async fn demo(addr: SocketAddr) -> Result<(), wireframe::client::ClientError> {
/// let pool = WireframeClient::builder()
///     .connect_pool(addr, ClientPoolConfig::default())
///     .await?;
/// let mut session: PoolHandle<_, _, _> = pool.handle();
/// let lease = session.acquire().await?;
/// drop(lease);
/// # Ok(())
/// # }
/// ```
pub struct PoolHandle<S, P, C>
where
    S: Serializer + Clone + Send + Sync + 'static,
    P: bincode::Encode + Clone + Send + Sync + 'static,
    C: Send + 'static,
{
    /// Command handle onto the pool's scheduler task.
    ///
    /// Holding a clone keeps the scheduler alive, which is what lets a handle
    /// outlive [`WireframeClientPool`](super::WireframeClientPool) without
    /// leaving queued work unserviced.
    scheduler: SchedulerHandle<S, P, C>,
    /// Shared slot storage used by the caller-side immediate grant.
    ///
    /// Deliberately weak: the probe upgrades it for the duration of one
    /// attempt and drops that strong reference with the probe or moves it into
    /// the lease. While the pool is open, the pool owner or its scheduler task
    /// holds the core alive, so the fast path works. After `close()` the
    /// scheduler task has ended and the pool owner is gone, so an idle handle
    /// cannot keep the core's sockets open.
    core: Weak<PoolCore<S, P, C>>,
    /// Scheduler identity removed when this handle is dropped.
    handle_id: u64,
    /// Whether this handle has ever sent an `Acquire` command.
    ///
    /// Only a registered handle has actor-side bookkeeping to remove, so a
    /// handle that only ever took the caller-side fast path sends no
    /// `DeregisterHandle` on drop.
    is_registered: bool,
}

impl<S, P, C> PoolHandle<S, P, C>
where
    S: Serializer + Clone + Send + Sync + 'static,
    P: bincode::Encode + Clone + Send + Sync + 'static,
    C: Send + 'static,
{
    /// Bind a scheduler-assigned identity to the pool's command handle.
    pub(crate) fn new(
        scheduler: SchedulerHandle<S, P, C>,
        core: &Arc<PoolCore<S, P, C>>,
        handle_id: u64,
    ) -> Self {
        Self {
            scheduler,
            core: Arc::downgrade(core),
            handle_id,
            is_registered: false,
        }
    }

    /// Acquire one pooled-client lease under the configured fairness policy.
    ///
    /// An uncontended acquisition grants immediately from the calling task
    /// when no actor-routed acquisition is in flight. Otherwise it falls back
    /// to the scheduler, which owns the waiter queues, admission limit, and
    /// shutdown transitions.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use std::net::SocketAddr;
    /// use wireframe::client::{ClientPoolConfig, PoolHandle, WireframeClient};
    ///
    /// # async fn demo(addr: SocketAddr) -> Result<(), wireframe::client::ClientError> {
    /// let pool = WireframeClient::builder()
    ///     .connect_pool(addr, ClientPoolConfig::default())
    ///     .await?;
    /// let mut session: PoolHandle<_, _, _> = pool.handle();
    /// let lease = session.acquire().await?;
    /// drop(lease);
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`ClientError`] if permit acquisition or pooled checkout fails,
    /// including when the pool has been closed.
    ///
    /// A closed pool reports [`ClientError::PoolClosed`]; a pool whose
    /// scheduler task failed reports [`ClientError::SchedulerFailed`].
    pub async fn acquire(&mut self) -> Result<PooledClientLease<S, P, C>, ClientError> {
        // Test-support builds can pin the pool to the pre-#945 actor-only
        // route, which is what lets one benchmark binary compare both routes.
        // A production build has no branch here at all.
        #[cfg(any(test, feature = "test-support"))]
        if !self.scheduler.uses_caller_fast_path() {
            return self.acquire_through_scheduler().await;
        }

        // Test builds use the async variant so the deterministic seam can
        // pause the probe; a production build calls the synchronous variant
        // directly and pays no future machinery.
        #[cfg(test)]
        let immediate = self.try_immediate_grant().await;
        #[cfg(not(test))]
        let immediate = self.try_immediate_grant_now();

        if let Some(lease) = immediate {
            return Ok(lease);
        }
        self.acquire_through_scheduler().await
    }

    /// Perform a complete request-response round trip through a fair lease.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use std::net::SocketAddr;
    /// use wireframe::client::{ClientPoolConfig, PoolHandle, WireframeClient};
    ///
    /// #[derive(bincode::Encode, bincode::Decode)]
    /// struct Ping(u8);
    ///
    /// #[derive(bincode::Encode, bincode::Decode)]
    /// struct Pong(u8);
    ///
    /// # async fn demo(addr: SocketAddr) -> Result<(), wireframe::client::ClientError> {
    /// let pool = WireframeClient::builder()
    ///     .connect_pool(addr, ClientPoolConfig::default())
    ///     .await?;
    /// let mut session: PoolHandle<_, _, _> = pool.handle();
    /// let _reply: Pong = session.call(&Ping(1)).await?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`ClientError`] if lease acquisition, serialization, decode, or
    /// transport I/O fails.
    pub async fn call<Req, Resp>(&mut self, request: &Req) -> Result<Resp, ClientError>
    where
        Req: EncodeWith<S>,
        Resp: DecodeWith<S>,
    {
        let lease = self.acquire().await?;
        lease.call(request).await
    }

    /// Route this acquisition through the scheduler mailbox.
    ///
    /// Marking the handle registered before the await is deliberate: the actor
    /// registers the identity lazily on the first `Acquire`, so even an
    /// acquisition cancelled while queued has a registration to remove.
    async fn acquire_through_scheduler(
        &mut self,
    ) -> Result<PooledClientLease<S, P, C>, ClientError> {
        self.is_registered = true;
        self.scheduler.acquire(self.handle_id).await
    }

    /// Try the caller-side immediate grant, including the test-only pause.
    #[cfg(test)]
    async fn try_immediate_grant(&self) -> Option<PooledClientLease<S, P, C>> {
        let probe = self.begin_immediate_grant()?;
        probe.0.fast_path_after_probe().await;
        self.finish_immediate_grant(probe)
    }

    /// Take an immediate probe when the gate is clear before it.
    ///
    /// The pre-probe check is an optimization, not the guarantee: a concurrent
    /// actor-routed acquisition may increment the pending count after this
    /// check. [`Self::finish_immediate_grant`] is where that is decided.
    pub(super) fn begin_immediate_grant(&self) -> Option<ImmediateProbe<S, P, C>> {
        let core = self.core.upgrade()?;
        if !self.fast_path_is_clear(&core) {
            return None;
        }
        let permit = core.try_acquire_permit()?;
        Some((core, permit))
    }

    /// Apply the post-probe re-check and build the lease.
    ///
    /// This re-check is the fast path's linearization point. A grant is only
    /// made when the scheduler is still running, the core has not observed
    /// shutdown, and no actor-routed acquisition is pending *after* the permit
    /// was taken. If any of those changed, the permit is dropped and the caller
    /// falls back to the scheduler, so a queued waiter cannot be overtaken and
    /// a concurrent pending increment takes priority.
    ///
    /// Because the probe holds a permit briefly, a caller that enqueues in that
    /// window may be recorded as a capacity wait and may park the actor's
    /// permit race; the dropped permit wakes that race, so the work is delayed
    /// rather than lost. The probe uses the slot's existing admission
    /// semaphore, so a fast grant can never exceed `max_in_flight_per_socket`,
    /// and it never registers the handle or enters a fairness queue.
    pub(super) fn finish_immediate_grant(
        &self,
        probe: ImmediateProbe<S, P, C>,
    ) -> Option<PooledClientLease<S, P, C>> {
        let (core, (slot_index, permit)) = probe;
        if !self.fast_path_is_clear(&core) {
            return None;
        }
        let lease = PooledClientLease::new(core, slot_index, permit)?;
        self.scheduler.record_immediate_grant();
        Some(lease)
    }

    /// Report whether no slow-path acquisition or lifecycle edge is in flight.
    ///
    /// The caller supplies the upgraded core so the probe and its re-check act
    /// on the same storage even if the pool owner drops in between.
    fn fast_path_is_clear(&self, core: &PoolCore<S, P, C>) -> bool {
        self.scheduler.is_running()
            && self.scheduler.pending_acquisitions() == 0
            && !core.is_shutdown()
    }

    /// Attempt one immediate grant without any await point.
    ///
    /// This is the production route. The deterministic sequence tests also use
    /// it to exercise the pre-check, probe, and post-check against a real core
    /// without driving a runtime.
    pub(super) fn try_immediate_grant_now(&self) -> Option<PooledClientLease<S, P, C>> {
        self.finish_immediate_grant(self.begin_immediate_grant()?)
    }

    /// Count one modelled actor-routed acquisition for the sequence tests.
    #[cfg(test)]
    pub(super) fn begin_pending_acquisition(&self) -> super::scheduler::PendingAcquisition {
        self.scheduler.begin_acquisition()
    }

    /// Count actor-routed acquisitions that are in flight or queued.
    #[cfg(test)]
    pub(super) fn pending_acquisitions(&self) -> usize { self.scheduler.pending_acquisitions() }

    /// Publish a failed lifecycle for the deterministic gate model.
    #[cfg(test)]
    pub(super) fn mark_failed_for_test(&self) { self.scheduler.mark_failed_for_test(); }
}

impl<S, P, C> Drop for PoolHandle<S, P, C>
where
    S: Serializer + Clone + Send + Sync + 'static,
    P: bincode::Encode + Clone + Send + Sync + 'static,
    C: Send + 'static,
{
    fn drop(&mut self) {
        if self.is_registered {
            self.scheduler.deregister(self.handle_id);
        }
    }
}
