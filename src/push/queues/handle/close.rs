//! Closing the connection a push handle belongs to.
//!
//! A handle is the one value an application holds for a live connection, so
//! it is also where a close is requested. The handle only records the request;
//! the connection task that owns the transport carries it out. See
//! [`crate::close`] for what each mode does.

use super::{Arc, CloseControl, FrameLike, PushHandle};
use crate::{
    close::{CloseError, CloseMode, CloseOutcome, CloseRequest},
    metrics::close::{CloseRequestKind, record_request_result},
};

impl<F: FrameLike> PushHandle<F> {
    /// Ask the connection to close, without waiting for it to do so.
    ///
    /// The call never blocks, so a handler may use it on its own connection:
    /// the reply it returns is still written before a graceful close runs,
    /// provided the handler returns and the write completes before the
    /// deadline. When the deadline passes first, the connection closes as an
    /// immediate close would, without the reply.
    /// Requests are idempotent, and an immediate request escalates a graceful
    /// close that is still draining.
    ///
    /// The request is recorded in `wireframe_close_requests_total` under its
    /// mode before this returns; `tests/connection_close/counters.rs` pins
    /// that boundary.
    ///
    /// # Errors
    ///
    /// Returns [`CloseError::Unattached`] when these queues are not driven by
    /// a server connection.
    ///
    /// # Examples
    ///
    /// Queues built directly have no connection task, so the request is
    /// refused instead of being silently dropped:
    ///
    /// ```rust
    /// use wireframe::{
    ///     close::{CloseError, CloseMode},
    ///     push::PushQueues,
    /// };
    ///
    /// let (_queues, handle) = PushQueues::<u8>::builder()
    ///     .unlimited()
    ///     .build()
    ///     .expect("failed to build PushQueues");
    /// assert_eq!(
    ///     handle.request_close(CloseMode::Immediate),
    ///     Err(CloseError::Unattached)
    /// );
    /// ```
    pub fn request_close(&self, mode: CloseMode) -> Result<CloseRequest, CloseError> {
        let result = self.0.close.request(mode);
        let kind = match mode {
            CloseMode::Graceful { .. } => CloseRequestKind::Graceful,
            CloseMode::Immediate => CloseRequestKind::Immediate,
        };
        record_request_result(kind, result);
        result
    }

    /// Ask the connection to close and wait until it has stopped.
    ///
    /// Resolves once the connection task has stopped processing and released
    /// its transport. A registered teardown callback may still be running.
    /// Closing a connection that has already ended is a reported no-op:
    /// [`CloseOutcome::AlreadyClosed`].
    ///
    /// A handler must not await this on its own connection: the connection
    /// cannot finish closing until the handler returns. Use
    /// [`request_close`](Self::request_close) or
    /// [`Response::close_after`](crate::response::Response::close_after)
    /// there instead.
    ///
    /// Dropping the returned future does not withdraw the request.
    ///
    /// # Errors
    ///
    /// Returns [`CloseError::Unattached`] when these queues are not driven by
    /// a server connection.
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use std::time::Duration;
    ///
    /// use wireframe::{
    ///     close::{CloseMode, CloseOutcome},
    ///     push::PushHandle,
    /// };
    ///
    /// async fn farewell(handle: PushHandle<Vec<u8>>) {
    ///     if handle.push_high_priority(b"bye".to_vec()).await.is_ok() {
    ///         let outcome = handle
    ///             .close(CloseMode::graceful(Duration::from_secs(5)))
    ///             .await;
    ///         // The peer may have left first, which is a reported no-op.
    ///         assert!(matches!(
    ///             outcome,
    ///             Ok(CloseOutcome::Flushed | CloseOutcome::Abandoned | CloseOutcome::AlreadyClosed)
    ///         ));
    ///     }
    /// }
    /// ```
    pub async fn close(&self, mode: CloseMode) -> Result<CloseOutcome, CloseError> {
        match self.request_close(mode)? {
            CloseRequest::AlreadyClosed => return Ok(CloseOutcome::AlreadyClosed),
            CloseRequest::Accepted | CloseRequest::AlreadyClosing => {}
        }
        Ok(self.0.close.wait_closed().await)
    }

    /// Share the close control with the connection task that will observe it.
    pub(crate) fn close_control(&self) -> Arc<CloseControl> { Arc::clone(&self.0.close) }

    /// The gate that serializes a producer's final enqueue with the seal.
    #[cfg(test)]
    pub(crate) fn seal_gate(&self) -> Arc<super::super::seal::SealGate> { Arc::clone(&self.0.seal) }
}
