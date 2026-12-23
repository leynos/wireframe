//! Closing a connection by its identifier.
//!
//! A task that holds only a [`ConnectionId`] closes that connection through
//! the registry. An identifier with no live connection behind it is a reported
//! no-op, because a connection that has already ended and an identifier that
//! never named one cannot be told apart.

use super::{ConnectionId, SessionRegistry};
use crate::{
    close::{CloseError, CloseMode, CloseOutcome, CloseRequest},
    metrics::close::{CloseOutcomeKind, inc_close_outcome},
    push::FrameLike,
};

impl<F: FrameLike> SessionRegistry<F> {
    /// Ask the connection named by `id` to close, without waiting for it.
    ///
    /// Returns [`CloseRequest::AlreadyClosed`] when no live connection is
    /// registered under `id`. See
    /// [`PushHandle::request_close`](crate::push::PushHandle::request_close).
    ///
    /// A request for an unknown or ended identifier is a reported no-op and
    /// records `wireframe_close_outcomes_total` under `already_closed`.
    ///
    /// # Errors
    ///
    /// Returns [`CloseError::Unattached`] when the entry was inserted by hand
    /// for queues that no server connection drives.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use wireframe::{
    ///     close::{CloseMode, CloseRequest},
    ///     session::{ConnectionId, SessionRegistry},
    /// };
    ///
    /// let registry = SessionRegistry::<u8>::default();
    /// assert_eq!(
    ///     registry.request_close(&ConnectionId::new(7), CloseMode::Immediate),
    ///     Ok(CloseRequest::AlreadyClosed)
    /// );
    /// ```
    pub fn request_close(
        &self,
        id: &ConnectionId,
        mode: CloseMode,
    ) -> Result<CloseRequest, CloseError> {
        self.get(id).map_or_else(
            || {
                inc_close_outcome(CloseOutcomeKind::AlreadyClosed);
                Ok(CloseRequest::AlreadyClosed)
            },
            |handle| handle.request_close(mode),
        )
    }

    /// Ask the connection named by `id` to close and wait until it has
    /// stopped.
    ///
    /// Returns [`CloseOutcome::AlreadyClosed`] when no live connection is
    /// registered under `id`. See
    /// [`PushHandle::close`](crate::push::PushHandle::close) for what the
    /// outcome proves and for the rule against awaiting it from a handler on
    /// its own connection.
    ///
    /// # Errors
    ///
    /// Returns [`CloseError::Unattached`] when the entry was inserted by hand
    /// for queues that no server connection drives.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use wireframe::{
    ///     close::{CloseMode, CloseOutcome},
    ///     session::{ConnectionId, SessionRegistry},
    /// };
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let registry = SessionRegistry::<u8>::default();
    /// let outcome = registry
    ///     .close(&ConnectionId::new(7), CloseMode::Immediate)
    ///     .await;
    /// assert_eq!(outcome, Ok(CloseOutcome::AlreadyClosed));
    /// # }
    /// ```
    pub async fn close(
        &self,
        id: &ConnectionId,
        mode: CloseMode,
    ) -> Result<CloseOutcome, CloseError> {
        // The handle is resolved before the wait so no registry guard is held
        // across it; the strong handle keeps the close control alive.
        let Some(handle) = self.get(id) else {
            inc_close_outcome(CloseOutcomeKind::AlreadyClosed);
            return Ok(CloseOutcome::AlreadyClosed);
        };
        handle.close(mode).await
    }
}

#[cfg(test)]
#[path = "session_close_tests.rs"]
mod tests;
