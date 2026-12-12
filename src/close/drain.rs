//! Server-wide drain signal observed by every connection.
//!
//! A server that stops with a drain deadline asks each connection to close
//! gracefully, and the same deadline bounds them all. The signal is the single
//! value both sides share: the server requests it once, and each connection
//! task watches it alongside its own close control, including connections
//! accepted after the request.

use std::sync::{Arc, OnceLock};
#[cfg(not(loom))]
use std::time::Duration;

use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

#[cfg(not(loom))]
use super::deadline_from;

/// Cloneable, one-shot request to drain every connection by a deadline.
///
/// A default signal is never requested, which is what a server run without a
/// drain control hands its connections.
#[derive(Clone, Debug, Default)]
pub(crate) struct DrainSignal {
    /// State shared by the server control and every connection.
    inner: Arc<DrainState>,
}

/// State behind one [`DrainSignal`].
#[derive(Debug, Default)]
struct DrainState {
    /// Cancelled once the drain has been requested.
    requested: CancellationToken,
    /// Instant the drain must finish by; set before `requested` fires.
    deadline: OnceLock<Instant>,
}

impl DrainSignal {
    /// Request a drain that must finish within `deadline` of now.
    ///
    /// The first request wins; a later one leaves its deadline in force. The
    /// clock is read here; a caller that already has the instant uses
    /// [`Self::request_at`].
    ///
    /// The server's `stop_with_drain` is the production caller. Server code is
    /// excluded from a `--cfg loom` build, where nothing drives the signal
    /// directly, so the method is gated to match.
    #[cfg(not(loom))]
    pub(crate) fn request(&self, deadline: Duration) -> bool {
        self.request_at(Instant::now(), deadline)
    }

    /// Request a drain that must finish within `deadline` of `now`.
    ///
    /// The instant-taking twin lets a caller that already read the clock
    /// request the drain without a second, hidden clock read. The first
    /// request wins; a later one leaves its deadline in force.
    ///
    /// The server's `stop_with_drain` is the production caller. Server code is
    /// excluded from a `--cfg loom` build, where nothing drives the signal
    /// directly, so the method is gated to match.
    #[cfg(not(loom))]
    pub(crate) fn request_at(&self, now: Instant, deadline: Duration) -> bool {
        // A deadline that is already set belongs to the first request.
        let first = self
            .inner
            .deadline
            .set(deadline_from(now, deadline))
            .is_ok();
        // Cancelled after the deadline is stored, so a connection woken by the
        // token always finds the deadline that goes with it. A repeat still
        // cancels, so waiters that arrived later proceed under the first
        // deadline.
        self.inner.requested.cancel();
        first
    }

    /// The deadline the first request stored, if one has been made.
    ///
    /// A connection that was already draining keeps its own deadline when the
    /// server request is forwarded to it, so a caller that must honour both
    /// reads this value rather than the control's.
    pub(crate) fn deadline(&self) -> Option<Instant> { self.inner.deadline.get().copied() }

    /// Complete once a drain is requested, yielding its deadline.
    ///
    /// The token is cancelled only after the deadline is stored, so a woken
    /// waiter finds it. Returning the deadline as an `Option` makes that
    /// invariant explicit rather than hiding a wall-clock fallback in the
    /// wait: a request without a stored deadline is treated by callers as
    /// already expired.
    pub(crate) async fn requested(&self) -> Option<Instant> {
        self.inner.requested.cancelled().await;
        self.deadline()
    }

    /// Complete once a requested drain has run out of time.
    pub(crate) async fn expired(&self) {
        if let Some(deadline) = self.requested().await {
            tokio::time::sleep_until(deadline).await;
        }
    }
}

/// The two server signals one accepted connection observes.
///
/// Grouped because they travel together from the accept loop to the
/// connection task, and because they differ in kind: cancelling `shutdown`
/// bounds work that cannot make progress, while requesting `drain` asks the
/// connection to finish what it accepted and close. The default value is never
/// cancelled and never requested, which is what a connection driven outside a
/// server is given.
#[derive(Clone, Debug, Default)]
pub(crate) struct ConnectionStop {
    /// Worker shutdown signal; cancelling it stops the connection.
    pub(crate) shutdown: CancellationToken,
    /// Server drain signal; requesting it closes the connection gracefully.
    pub(crate) drain: DrainSignal,
}

impl DrainSignal {
    /// A shared signal that is never requested, for fixtures that only
    /// borrow one.
    #[cfg(test)]
    pub(crate) fn never() -> Self { Self::default() }
}

impl ConnectionStop {
    /// Stop connections with `shutdown`, with a drain nobody can request.
    #[cfg(test)]
    pub(crate) fn stopped_by(shutdown: CancellationToken) -> Self {
        Self {
            shutdown,
            drain: DrainSignal::default(),
        }
    }
}

#[cfg(test)]
#[path = "drain_tests.rs"]
mod tests;
