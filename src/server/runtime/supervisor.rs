//! Server-supervisor ownership, cancellation, and terminal observation.

use std::{
    panic::{AssertUnwindSafe, resume_unwind},
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
};

use futures::{Future, FutureExt};
use tokio::select;
use tokio_util::{
    sync::{CancellationToken, DropGuardRef},
    task::TaskTracker,
};

use crate::{
    close::{ConnectionStop, DrainSignal},
    metrics::{
        ServerCancellationReason,
        inc_server_supervisor_abnormal_termination,
        inc_server_supervisor_cancellation,
    },
};

/// Supervisor has not yet observed completion or cancellation.
const SUPERVISOR_RUNNING: u8 = 0;
/// Shutdown was requested through the supplied shutdown future.
const SUPERVISOR_GRACEFUL: u8 = 1;
/// The foreground supervisor future was dropped before shutdown completed.
const SUPERVISOR_DROPPED: u8 = 2;
/// All tracked worker tasks completed before a shutdown request.
const SUPERVISOR_FINISHED: u8 = 3;

/// Shares one terminal cancellation reason with the supervisor's accept loops.
#[derive(Clone, Debug)]
pub(in crate::server) struct SupervisorLifecycle {
    /// Atomic cancellation state shared only for bounded observability labels.
    state: Arc<AtomicU8>,
}

impl SupervisorLifecycle {
    /// Start lifecycle observation before worker tasks are created.
    pub(super) fn new() -> Self {
        Self {
            state: Arc::new(AtomicU8::new(SUPERVISOR_RUNNING)),
        }
    }

    /// Record intentional cancellation before notifying the accept loops.
    pub(super) fn record_graceful_cancellation(&self) {
        self.state.store(SUPERVISOR_GRACEFUL, Ordering::Release);
        record_supervisor_cancellation(ServerCancellationReason::Graceful);
    }

    /// Record cancellation caused by the foreground supervisor being dropped.
    pub(super) fn record_dropped_cancellation(&self) {
        if self
            .state
            .compare_exchange(
                SUPERVISOR_RUNNING,
                SUPERVISOR_DROPPED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            record_supervisor_cancellation(ServerCancellationReason::Dropped);
        }
    }

    /// Record that all tracked workers ended without a cancellation request.
    pub(super) fn record_completion_without_cancellation(&self) {
        self.state.store(SUPERVISOR_FINISHED, Ordering::Release);
    }

    /// Translate the atomic terminal state into the metrics-facing reason.
    pub(in crate::server) fn cancellation_reason(&self) -> ServerCancellationReason {
        match self.state.load(Ordering::Acquire) {
            SUPERVISOR_GRACEFUL => ServerCancellationReason::Graceful,
            SUPERVISOR_DROPPED | SUPERVISOR_RUNNING | SUPERVISOR_FINISHED => {
                ServerCancellationReason::Dropped
            }
            _ => ServerCancellationReason::Dropped,
        }
    }
}

/// Emit observability for one bounded supervisor cancellation reason.
fn record_supervisor_cancellation(reason: ServerCancellationReason) {
    inc_server_supervisor_cancellation(reason);
    tracing::info!(
        event = "server_supervisor_cancellation",
        reason = reason.label(),
        "server_supervisor_cancellation",
    );
}

/// Emit observability for an unexpected supervisor terminal outcome.
pub(super) fn record_supervisor_abnormal_termination(message: &str) {
    inc_server_supervisor_abnormal_termination();
    tracing::error!(
        event = "server_supervisor_abnormal_termination",
        panic_message = %message,
        "server supervisor terminated abnormally",
    );
}

/// Cancels accept loops when its supervisor frame is abandoned.
pub(super) struct SupervisorCancellationDropGuard<'a> {
    /// Tokio cancellation guard that fires when the supervisor future drops.
    _guard: DropGuardRef<'a>,
    /// Shared lifecycle state updated before the Tokio guard cancels workers.
    lifecycle: SupervisorLifecycle,
}

impl<'a> SupervisorCancellationDropGuard<'a> {
    /// Pair Tokio's cancellation guard with lifecycle accounting.
    pub(super) const fn new(guard: DropGuardRef<'a>, lifecycle: SupervisorLifecycle) -> Self {
        Self {
            _guard: guard,
            lifecycle,
        }
    }
}

impl Drop for SupervisorCancellationDropGuard<'_> {
    fn drop(&mut self) { self.lifecycle.record_dropped_cancellation(); }
}

/// State whose ownership must survive a supervisor panic long enough to drain.
pub(super) struct SupervisorRuntime {
    /// Cancellation signal owned by the supervisor for workers and panic cleanup.
    pub(super) worker_shutdown_token: CancellationToken,
    /// Stops the accept loops alone, so a drain can quiesce the listener while
    /// accepted connections finish. A child of the worker token, so cancelling
    /// that still stops the loops.
    pub(super) accept_shutdown_token: CancellationToken,
    /// Drain request shared with the shutdown control and every connection.
    pub(super) drain: DrainSignal,
    /// Bounded cancellation reason shared with accept-loop observability.
    pub(super) lifecycle: SupervisorLifecycle,
    /// Every accept and connection task that must drain before publication.
    pub(super) tracker: TaskTracker,
}

impl SupervisorRuntime {
    /// Create one supervisor-owned cancellation and task-lifetime context.
    pub(super) fn new(worker_shutdown_token: CancellationToken, drain: DrainSignal) -> Self {
        Self {
            accept_shutdown_token: worker_shutdown_token.child_token(),
            worker_shutdown_token,
            drain,
            lifecycle: SupervisorLifecycle::new(),
            tracker: TaskTracker::new(),
        }
    }

    /// The stop and drain signals handed to each accepted connection.
    pub(super) fn connection_stop(&self) -> ConnectionStop {
        ConnectionStop {
            shutdown: self.worker_shutdown_token.clone(),
            drain: self.drain.clone(),
        }
    }
}

/// Wait for a stop, a drain, or for all tracked workers to complete.
///
/// A stop cancels the worker token at once. A drain is a two-step stop: the
/// accept loops are cancelled first, so nothing new is accepted, while each
/// connection closes gracefully under the drain's deadline. The worker token
/// is cancelled only once that drain is over — because every tracked task
/// finished, because the deadline passed, or because a stop arrived meanwhile
/// — so it bounds whatever a connection could not finish in time.
pub(super) async fn await_supervisor_termination<S>(shutdown: S, supervisor: &SupervisorRuntime)
where
    S: Future<Output = ()>,
{
    let SupervisorRuntime {
        worker_shutdown_token,
        accept_shutdown_token,
        drain,
        lifecycle,
        tracker,
    } = supervisor;
    tokio::pin!(shutdown);
    select! {
        () = &mut shutdown => {
            lifecycle.record_graceful_cancellation();
            worker_shutdown_token.cancel();
        }
        deadline = drain.requested() => {
            lifecycle.record_graceful_cancellation();
            accept_shutdown_token.cancel();
            match deadline {
                Some(deadline) => {
                    select! {
                        () = &mut shutdown => {}
                        () = tokio::time::sleep_until(deadline) => {}
                        () = tracker.wait() => {}
                    }
                }
                // A request without a stored deadline is treated as already
                // expired; the drain still waits for the tracker to settle.
                None => {
                    select! {
                        () = &mut shutdown => {}
                        () = tracker.wait() => {}
                    }
                }
            }
            worker_shutdown_token.cancel();
        }
        () = tracker.wait() => lifecycle.record_completion_without_cancellation(),
    }
}

/// Run a supervisor future and drain its tracker before resuming a panic.
///
/// The tracker remains outside the caught future so its task ownership
/// survives unwinding long enough to cancel accept loops and await release.
pub(super) async fn run_with_panic_cleanup<S>(
    supervisor: S,
    shutdown_token: &CancellationToken,
    tracker: &TaskTracker,
) -> Result<(), crate::server::ServerError>
where
    S: Future<Output = Result<(), crate::server::ServerError>>,
{
    match AssertUnwindSafe(supervisor).catch_unwind().await {
        Ok(result) => result,
        Err(panic) => {
            shutdown_token.cancel();
            tracker.close();
            tracker.wait().await;
            resume_unwind(panic);
        }
    }
}

#[cfg(test)]
#[path = "supervisor_tests.rs"]
mod tests;
