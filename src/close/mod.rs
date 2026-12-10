//! Server-initiated connection close.
//!
//! An application ends one connection through its
//! [`PushHandle`](crate::push::PushHandle), through the
//! [`SessionRegistry`](crate::session::SessionRegistry) entry that names it, or
//! from the handler that is answering it with
//! [`Response::close_after`](crate::response::Response::close_after). Each
//! route records the same request in the connection's close control, and the
//! connection task that owns the transport carries it out.
//!
//! Two modes exist:
//!
//! - [`CloseMode::Graceful`] stops reading, lets the work already in flight finish, writes the
//!   output the connection had already accepted, and then closes. The deadline bounds all of it: a
//!   peer that stops reading, or a handler that never returns, is abandoned when it passes.
//! - [`CloseMode::Immediate`] cancels the connection's work and closes without writing anything
//!   further.
//!
//! Wireframe decides nothing about *which* connection to close, what to send
//! first, or why: that remains application policy. The outcome reports only
//! local transport evidence, never a delivery receipt.

mod control;
mod drain;

use std::time::Duration;

use thiserror::Error;
use tokio::time::Instant;

pub(crate) use self::{
    control::{CloseControl, ClosedGuard},
    drain::{ConnectionStop, DrainSignal},
};

/// Longest deadline a close or a drain is ever given.
///
/// Roughly thirty years, matching the far-future instant Tokio itself uses. A
/// longer request is clamped to it: the timer adds its own rounding to a
/// deadline, so an instant merely near the clock's limit could still overflow
/// when it is slept on.
const FAR_FUTURE: Duration = Duration::from_hours(24 * 365 * 30);

/// Resolve a relative deadline against the clock, clamped to [`FAR_FUTURE`].
#[cfg(not(loom))]
fn deadline_after(deadline: Duration) -> Instant { deadline_from(Instant::now(), deadline) }

/// Resolve `deadline` from an explicit start, clamped to [`FAR_FUTURE`].
///
/// A handler's deadline starts when it returned its response and the route
/// service published it, which can precede the request that records it, so the
/// start is passed in rather than read
/// from the clock here.
pub(crate) fn deadline_from(started: Instant, deadline: Duration) -> Instant {
    started + deadline.min(FAR_FUTURE)
}

/// How a connection should be closed.
///
/// # Examples
///
/// ```rust
/// use std::time::Duration;
///
/// use wireframe::close::CloseMode;
///
/// let graceful = CloseMode::graceful(Duration::from_secs(5));
/// assert_eq!(
///     graceful,
///     CloseMode::Graceful {
///         deadline: Duration::from_secs(5)
///     }
/// );
/// assert_ne!(graceful, CloseMode::Immediate);
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CloseMode {
    /// Stop reading, write the output already accepted, then close.
    ///
    /// Requests not yet dispatched are discarded. A reply being written and
    /// the frames already queued on the connection's push lanes are written
    /// first. Pushes offered once the connection has sealed its lanes are refused
    /// with [`PushError::Closed`](crate::push::PushError::Closed).
    Graceful {
        /// Longest the close may take, measured from the request.
        ///
        /// When it passes, the connection closes as if
        /// [`CloseMode::Immediate`] had been requested.
        deadline: Duration,
    },
    /// Cancel the connection's work and close without writing anything more.
    ///
    /// A handler that is still running is dropped, and queued output is
    /// discarded.
    Immediate,
}

impl CloseMode {
    /// Build a graceful close bounded by `deadline`.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use std::time::Duration;
    ///
    /// use wireframe::close::CloseMode;
    ///
    /// let mode = CloseMode::graceful(Duration::from_millis(250));
    /// assert!(matches!(mode, CloseMode::Graceful { .. }));
    /// ```
    #[must_use]
    pub const fn graceful(deadline: Duration) -> Self { Self::Graceful { deadline } }
}

/// What a close request did when it was recorded.
///
/// Returned by the non-blocking request methods, which do not wait for the
/// connection to finish closing.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CloseRequest {
    /// The request changed what the connection will do.
    ///
    /// Either it was the first request, or it escalated a graceful close that
    /// was still draining to an immediate one.
    Accepted,
    /// The connection was already closing at least as forcefully.
    ///
    /// A later graceful request neither extends nor shortens the deadline of
    /// the first.
    AlreadyClosing,
    /// No live connection was there to close: a reported no-op.
    ///
    /// The connection had already ended, or the identifier never named one.
    AlreadyClosed,
}

/// How a connection ended, as observed by a caller that waited for the close.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CloseOutcome {
    /// Every frame the connection had accepted was handed to the transport
    /// before it closed.
    ///
    /// The drain and a producer's final enqueue share a gate, so a push that
    /// races the seal is refused with
    /// [`PushError::Closed`](crate::push::PushError::Closed) rather than
    /// accepted into a lane the drain has already left. This is local
    /// transport evidence only. It does not prove the peer read the frames.
    Flushed,
    /// The connection closed without that evidence.
    ///
    /// The close was immediate, the graceful deadline passed, the transport
    /// failed, or the connection ended for another reason, such as a server
    /// stop, before the drain completed.
    Abandoned,
    /// No live connection was there to close: a reported no-op.
    ///
    /// The connection had already ended, or the identifier never named one.
    AlreadyClosed,
}

/// Why a close request could not be recorded.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum CloseError {
    /// The handle's queues are not driven by a server connection.
    ///
    /// Push queues built directly with
    /// [`PushQueues::builder`](crate::push::PushQueues::builder) have no
    /// connection task that could carry out the close.
    #[error("push handle is not attached to a server connection")]
    Unattached,
}
