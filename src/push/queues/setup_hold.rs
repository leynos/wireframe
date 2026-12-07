//! Marks push queues whose connection has not started draining them.
//!
//! A server publishes a connection's push handle before the application's
//! setup callback runs, so the callback can address its own connection. Until
//! setup returns, nothing drains the queues. An awaited push that found a lane
//! full in that window would wait for capacity that only the end of setup can
//! free, and when the waiting task is setup itself the connection could never
//! start.
//!
//! [`SetupHold`] is how the awaited push helpers tell that window from normal
//! back-pressure. While the hold is set, a full lane is reported as
//! [`PushError::QueueFull`](super::PushError::QueueFull) at once instead of
//! being waited on. Queues built outside a server are never held, so their
//! awaited pushes keep waiting for capacity exactly as before.

use std::sync::atomic::{AtomicBool, Ordering};

/// Whether a connection's push queues are still waiting for setup to finish.
#[derive(Debug, Default)]
pub(crate) struct SetupHold(AtomicBool);

impl SetupHold {
    /// Create a hold that is not set: the queues are, or may be, drained.
    pub(crate) const fn released() -> Self { Self(AtomicBool::new(false)) }

    /// Record that nothing will drain the queues until setup has finished.
    pub(crate) fn hold(&self) { self.0.store(true, Ordering::Release); }

    /// Record that the connection is about to drain the queues.
    pub(crate) fn release(&self) { self.0.store(false, Ordering::Release); }

    /// Return whether an awaited push must not wait for capacity.
    pub(crate) fn is_held(&self) -> bool { self.0.load(Ordering::Acquire) }
}
