//! Sink failures from the routed client operations.
//!
//! Kept apart from [`super::error`] so the client error module stays within the
//! repository's module-size limit. The type is re-exported at the same paths.

/// Failures delivering an unsolicited inbound frame to the caller's sink.
///
/// Routed operations classify every inbound frame before rejecting it for a
/// correlation mismatch. A frame classified as unsolicited is delivered with
/// `try_send`; when the bounded sink cannot accept it, the packet is retained
/// by [`UnsolicitedRouter`](crate::client::UnsolicitedRouter) rather than
/// dropped. Recover it with
/// [`take_rejected`](crate::client::UnsolicitedRouter::take_rejected) and
/// replace the connection before starting another routed operation: recovery
/// does not restore request/reply synchronization, because the failed
/// operation's reply may still be unread.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum UnsolicitedSinkError {
    /// The bounded sink is full; the rejected frame is retained.
    ///
    /// The connection is unsafe for pooled reuse because the frame was
    /// consumed from the wire without reaching the application.
    #[error(
        "unsolicited frame sink is full; the frame was retained, call take_rejected() to recover \
         it and recycle the connection"
    )]
    Full,
    /// The sink's receiver was dropped; the rejected frame is retained.
    ///
    /// The connection is unsafe for pooled reuse because the frame was
    /// consumed from the wire without reaching the application.
    #[error(
        "unsolicited frame sink is closed; the frame was retained, call take_rejected() to \
         recover it and recycle the connection"
    )]
    Closed,
    /// An earlier failed delivery left a packet that must be recovered first.
    ///
    /// The variant records the caller's ordering obligation. Whether the
    /// underlying connection is reusable depends on the failure that retained
    /// the packet: `Full` and `Closed` require a replacement connection even
    /// after recovery.
    #[error(
        "an unsolicited frame is retained after an earlier sink failure; call take_rejected() \
         before starting another routed operation"
    )]
    RejectedPending,
}

impl UnsolicitedSinkError {
    /// Return `true` when the failure lost a frame and the connection must not
    /// be reused.
    ///
    /// A retained packet that the caller has not yet recovered is a caller
    /// ordering issue, not damaged transport state.
    #[must_use]
    pub const fn should_recycle_connection(&self) -> bool {
        matches!(self, Self::Full | Self::Closed)
    }
}
