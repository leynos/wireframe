//! The handler run and the close a route handler publishes behind middleware.
//!
//! A push write can block on a peer that stopped reading while the peer is
//! still observed, so the handler keeps being polled during the write. This
//! module owns that run state and the watch on the slot a route handler
//! publishes its response through, which lets a graceful close deadline start
//! before post-handler middleware returns.

use std::{future::Future, io, pin::Pin};

use futures::Sink;
use log::warn;
use tokio::time::Instant;

use super::ResponseContext;
use crate::{
    app::Envelope,
    close::{CloseError, CloseMode},
    codec::FrameCodec,
    connection::ConnectionActor,
    hooks::ErasedProtocolError,
    middleware::DeferredSlot,
    push::FrameLike,
    serializer::Serializer,
};

/// The handler future plus a response it produced during a push write.
///
/// A push write can block on a peer that stopped reading while the peer is
/// still observed, so the handler keeps being polled during the write. Once it
/// completes, its response is stored here and the future is never polled
/// again, because polling a completed future is not allowed.
pub(super) struct HandlerRun<'a, Fut: Future> {
    /// Handler future, polled until it completes.
    pub(super) call: Pin<&'a mut Fut>,
    /// Response captured when the handler finished during a push write.
    pub(super) finished: Option<Fut::Output>,
    /// When the response was captured, which starts any close deadline.
    pub(super) finished_at: Option<Instant>,
    /// Reads the close a response asks for, if any.
    ///
    /// A function pointer keeps the run independent of the response type, so
    /// the connection can record a handler's close as soon as it is produced
    /// rather than after a blocked push write finishes.
    pub(super) close_mode: fn(&Fut::Output) -> Option<CloseMode>,
    /// Slot a route handler publishes its response through.
    ///
    /// The handler's response exists here as soon as the route service builds
    /// it, even while post-handler middleware still runs, so its close can be
    /// recorded before the chain returns.
    pub(super) close_slot: Option<DeferredSlot>,
    /// Whether the slot's close has yet to be recorded.
    pub(super) watching_close: bool,
}

impl<Fut: Future> HandlerRun<'_, Fut> {
    /// Resolve with the handler's response unless it already finished.
    ///
    /// The future stays pending once the response is stored, so this can stay
    /// one arm of a `select!` without polling the completed handler again.
    pub(super) async fn poll_while_running(&mut self) -> Fut::Output {
        if self.finished.is_some() {
            return std::future::pending().await;
        }
        self.call.as_mut().await
    }

    /// Whether a route handler's close has yet to be recorded.
    pub(super) const fn is_watching_close(&self) -> bool { self.watching_close }

    /// Record the close a route handler published behind its middleware.
    ///
    /// The slot is filled by the route service as soon as the handler returns,
    /// so this bounds middleware that is still awaiting. An immediate close is
    /// left for delivery, because it delivers its reply in full. Returns whether
    /// a graceful deadline was recorded with its build-time start; a caller
    /// completing the response uses that to avoid restarting the deadline from
    /// the completion instant.
    pub(super) fn record_route_close<P>(
        &mut self,
        actor: &mut ConnectionActor<Envelope, ErasedProtocolError, P>,
    ) -> bool
    where
        P: FrameLike,
    {
        if !self.watching_close {
            return false;
        }
        let close = self.close_slot.as_ref().and_then(DeferredSlot::close);
        // Only a graceful deadline is recorded here, so only it ends the
        // watch. An immediate close is applied after delivery; if an earlier
        // call asked for one, a later call's graceful deadline must still be
        // seen and enforced while middleware remains pending.
        let recorded = close.is_some_and(|(mode, _)| matches!(mode, CloseMode::Graceful { .. }));
        if recorded {
            self.watching_close = false;
        }
        if let Err(error) = actor.close_after_reply_started(close) {
            // A server connection always carries a close control, so an
            // unrecordable close is a defect the connection boundary reports.
            warn!("the reply's close could not be recorded while middleware ran: {error}");
        }
        recorded
    }
}

/// Wait for a route handler's published response, if a slot exists.
pub(super) async fn slot_filled(slot: Option<&DeferredSlot>) {
    match slot {
        Some(published) => published.filled().await,
        None => std::future::pending().await,
    }
}

/// Await the handler while still recording a close it publishes.
///
/// Once every lane is closed the handler is the only thing that can end the
/// run, but post-handler middleware may still be pending. The publication slot
/// stays watched so a graceful deadline bounds that middleware rather than
/// starting only once the chain returns. Shutdown is deliberately not observed
/// here, matching the direct await this replaces.
pub(super) async fn await_handler_with_close<Resp, S, K, F>(
    ctx: &mut ResponseContext<'_, S, K, F>,
    handler: &mut HandlerRun<'_, impl Future<Output = Resp>>,
) -> Resp
where
    S: Serializer + Send + Sync,
    K: Sink<F::Frame, Error = io::Error> + Unpin + Send,
    F: FrameCodec,
{
    loop {
        let watch = handler.close_slot.clone();
        let watching = handler.is_watching_close();
        let finished = tokio::select! {
            biased;
            response = handler.poll_while_running() => Some(response),
            () = slot_filled(watch.as_ref()), if watching => None,
        };
        if let Some(response) = finished {
            return response;
        }
        handler.record_route_close(&mut *ctx.actor);
    }
}

/// Record a response the handler produced while a push write was blocked.
///
/// Only a graceful request is recorded here. A close the route published in the
/// slot is recorded with its build-time start first; the completion instant is
/// only a fallback for a `close_mode` request that has no deferred slot, so the
/// deadline never restarts from when the handler finished. An immediate close
/// is applied after the reply is delivered, because an immediate close still
/// delivers its reply in full.
pub(super) fn record_blocked_finish<P, Fut>(
    handler: &mut HandlerRun<'_, Fut>,
    actor: &mut ConnectionActor<Envelope, ErasedProtocolError, P>,
    pending: Fut::Output,
) -> Result<(), CloseError>
where
    P: FrameLike,
    Fut: Future,
{
    let finished_at = Instant::now();
    handler.finished_at = Some(finished_at);
    let mode = (handler.close_mode)(&pending);
    if matches!(mode, Some(CloseMode::Graceful { .. })) && !handler.record_route_close(actor) {
        actor.close_after_reply_at(mode, finished_at)?;
    }
    handler.finished = Some(pending);
    Ok(())
}
