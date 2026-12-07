//! The connection loop's view of its inactivity deadline.
//!
//! [`InactivityTimer`] is the reading half of the deadline an
//! [`InactivityHandle`] writes. The loop waits on it beside its other work,
//! and checks it at the top of every step, so an expiry is delivered on the
//! connection's own task and never while a frame is part-written.

use std::time::Duration;

use tokio::{
    sync::watch,
    time::{Instant, sleep_until},
};

use super::InactivityHandle;

/// Reads one connection's inactivity deadline for its loop.
#[derive(Debug)]
pub(crate) struct InactivityTimer {
    /// Handle the loop applies an expiry decision through.
    handle: InactivityHandle,
    /// Current deadline, absent while it is disarmed.
    deadline: watch::Receiver<Option<Instant>>,
}

impl InactivityTimer {
    /// Pair a handle with a subscription to the deadline it writes.
    pub(super) const fn new(
        handle: InactivityHandle,
        deadline: watch::Receiver<Option<Instant>>,
    ) -> Self {
        Self { handle, deadline }
    }

    /// Return the handle that re-arms or disarms this deadline.
    pub(crate) const fn handle(&self) -> &InactivityHandle { &self.handle }

    /// Return the deadline as it stands now, absent while it is disarmed.
    ///
    /// A handle on another task can move the deadline at any moment, so a
    /// judgement that asks more than one question of it takes one reading and
    /// answers them all from that.
    pub(crate) fn deadline(&self) -> Option<Instant> { *self.deadline.borrow() }

    /// Return how long the connection had been inactive at `now`, given that
    /// its deadline was `deadline`.
    ///
    /// The result is `None` while the deadline is still ahead of `now`.
    /// Otherwise it is the configured period plus however long the loop took
    /// to reach the check.
    pub(crate) fn idle_at(&self, deadline: Instant, now: Instant) -> Option<Duration> {
        let overdue = now.checked_duration_since(deadline)?;
        Some(self.handle.period().saturating_add(overdue))
    }

    /// Return how long the connection has been inactive, if it has expired.
    ///
    /// The result is `None` while the deadline is disarmed or still ahead of
    /// `now`.
    #[cfg(test)]
    pub(crate) fn expired_for(&self, now: Instant) -> Option<Duration> {
        self.idle_at(self.deadline()?, now)
    }

    /// Wait until the deadline passes.
    ///
    /// A re-arm that lands during the wait moves the deadline rather than
    /// ending the wait, and a disarmed deadline waits for the next arm. The
    /// future holds no state of its own, so dropping it loses nothing.
    pub(crate) async fn expired(&mut self) {
        loop {
            let current = *self.deadline.borrow_and_update();
            let changed = self.deadline.changed();
            match current {
                Some(due) => {
                    tokio::select! {
                        biased;
                        () = sleep_until(due) => return,
                        _ = changed => {}
                    }
                }
                None => park_unless_changed(changed.await).await,
            }
        }
    }
}

/// Return once a disarmed deadline has changed.
///
/// The timer owns a handle, so the sender outlives every wait and the error
/// cannot occur. Parking on it keeps a broken invariant from spinning the
/// connection task.
async fn park_unless_changed(changed: Result<(), watch::error::RecvError>) {
    if changed.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Wait for `timer` to expire, or forever when no deadline is configured.
///
/// The never-ready future lets one race cover both cases, so a connection
/// without a deadline pays for no timer at all.
pub(crate) async fn expired(timer: Option<&mut InactivityTimer>) {
    match timer {
        Some(armed) => armed.expired().await,
        None => std::future::pending().await,
    }
}
