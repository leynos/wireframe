//! The actor's close-protocol state and its record-keeping commands.
//!
//! These methods live apart from the general setters because they share one
//! concern: the connection's close control, the seal gate its producers use,
//! and the counts a close reports. Each mutator names the record it writes, so
//! a call site shows that it changes close state rather than merely reading it.

use std::sync::Arc;

use tokio::time::Instant;

use super::ConnectionActor;
use crate::{
    app::Packet,
    close::{CloseControl, CloseError, CloseMode, CloseRequest},
    correlation::CorrelatableFrame,
    metrics::close::{CloseRequestKind, record_optional_request_result},
    push::FrameLike,
};

impl<F, E, P> ConnectionActor<F, E, P>
where
    F: FrameLike + CorrelatableFrame + Packet,
    E: std::fmt::Debug,
    P: FrameLike,
{
    /// Install the close control of the server connection this actor serves.
    ///
    /// A response that asks for its connection to be closed is delivered by
    /// the actor, so the actor is where that request is recorded. A standalone
    /// actor has no connection task that could carry a close out and keeps
    /// none.
    pub(crate) fn set_close_control(&mut self, close: Arc<CloseControl>) {
        self.close = Some(close);
    }

    /// The gate that serializes a producer's final enqueue with the seal.
    pub(crate) fn seal_gate(&self) -> Arc<crate::push::queues::seal::SealGate> {
        Arc::clone(&self.seal)
    }

    /// Count one accepted push frame that reached the transport.
    pub(crate) fn record_frame_written(&self) {
        if let Some(close) = &self.close {
            close.frame_written();
        }
    }

    /// Record that every accepted push frame reached the transport.
    ///
    /// The push-batch path that drains after a peer half-close ends the
    /// connection without returning to the loop, so it reports its completed
    /// drain here rather than leaving a waiting close to observe `Abandoned`.
    pub(crate) fn record_flushed(&self) {
        if let Some(close) = &self.close {
            close.record_flushed();
        }
    }

    /// Take the accepted push frames that never reached the transport.
    pub(crate) fn take_undelivered_count(&self) -> usize {
        self.close
            .as_ref()
            .map_or(0, |close| close.take_undelivered())
    }

    /// Record a close a route handler asked for before its middleware returned.
    ///
    /// Only a graceful deadline is enforced here. It starts when the handler
    /// built its response, which can be while post-handler middleware still
    /// runs, so the connection loop bounds that middleware by the deadline.
    /// An immediate close is still applied after delivery, because an
    /// immediate close delivers its reply in full.
    ///
    /// # Errors
    ///
    /// Returns [`CloseError::Unattached`] when a graceful close was requested
    /// but the actor serves no connection to record it on. The caller decides
    /// whether that is a defect to report or a standalone actor's no-op.
    pub(crate) fn close_after_reply_started(
        &self,
        close: Option<(CloseMode, Instant)>,
    ) -> Result<Option<CloseRequest>, CloseError> {
        let Some((mode, started)) = close else {
            return Ok(None);
        };
        let CloseMode::Graceful { deadline } = mode else {
            return Ok(None);
        };
        let at = crate::close::deadline_from(started, deadline);
        // The caller decides what an unrecordable close means: a standalone
        // actor has no connection task, while a server connection always has
        // one and a refusal is a defect the boundary must report.
        let result = self
            .close
            .as_ref()
            .map_or(Err(CloseError::Unattached), |control| {
                control.request_drain_by(at).map(Some)
            });
        record_optional_request_result(CloseRequestKind::Graceful, result);
        result
    }

    /// Carry out the close a reply asked for, once that reply is written.
    ///
    /// A standalone actor has no connection task to close, so the refusal is
    /// returned to the caller; it owns the connection's lifetime.
    ///
    /// # Errors
    ///
    /// Returns [`CloseError::Unattached`] when a close was requested but the
    /// actor serves no connection to record it on.
    pub(crate) fn close_after_reply(
        &self,
        requested: Option<CloseMode>,
    ) -> Result<Option<CloseRequest>, CloseError> {
        self.close_after_reply_at(requested, Instant::now())
    }

    /// Carry out a reply close decided against `now`.
    ///
    /// The instant is the handler's completion, so a graceful deadline starts
    /// from the handler rather than from the end of its push write.
    ///
    /// Records the request in `wireframe_close_requests_total` under its mode,
    /// including an unattached refusal the caller must act on.
    pub(crate) fn close_after_reply_at(
        &self,
        requested: Option<CloseMode>,
        now: Instant,
    ) -> Result<Option<CloseRequest>, CloseError> {
        let Some(mode) = requested else {
            return Ok(None);
        };
        // The caller decides what an unrecordable close means; a server
        // connection always carries a control, so a refusal there is a defect.
        let kind = match mode {
            CloseMode::Graceful { .. } => CloseRequestKind::Graceful,
            CloseMode::Immediate => CloseRequestKind::Immediate,
        };
        let result = self
            .close
            .as_ref()
            .map_or(Err(CloseError::Unattached), |close| {
                close.request_at(mode, now).map(Some)
            });
        record_optional_request_result(kind, result);
        result
    }

    /// Whether the connection this actor serves has been asked to close.
    ///
    /// Work that has not started must not start once this is true: a graceful
    /// close writes only what the connection had already accepted.
    pub(crate) fn is_closing(&self) -> bool {
        self.close.as_ref().is_some_and(|close| close.is_closing())
    }
}
