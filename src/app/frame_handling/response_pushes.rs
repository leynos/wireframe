//! Draining a connection's push queues while a handler runs.
//!
//! The connection loop is the only consumer of a connection's push queues, so a
//! handler that fills a lane while it runs could otherwise wait for itself.
//! These helpers poll the queues alongside the handler and write each frame
//! they take under the same shutdown and idle-grace bounds the actor applies to
//! its own output. A push write can block on a peer that stopped reading while
//! still connected, so the handler keeps being polled during that write rather
//! than waiting for the transport.

use std::{future::Future, io, pin::Pin, time::Duration};

use futures::Sink;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::ResponseContext;
use crate::{
    app::{Envelope, Packet, PushWriteDiagnostics, codec_driver::ActorFrameSink},
    close::CloseMode,
    codec::FrameCodec,
    connection::{ConnectionActor, PendingPushes, PushSink},
    correlation::CorrelatableFrame,
    hooks::ErasedProtocolError,
    metrics::PushWriteAbandonReason,
    middleware::DeferredSlot,
    push::FrameLike,
    serializer::Serializer,
};

/// Run the handler while the connection's push queues keep being drained.
///
/// The connection loop is the only consumer of the connection's push queues, so
/// a handler that awaits a push into a full lane would otherwise wait for
/// itself: the loop cannot poll the lanes again until this call returns. Polling
/// them alongside the handler hands the lane capacity back, and each batch is
/// written before the next select, so a slow handler cannot accumulate queued
/// pushes in memory and no frame is held longer than the handler run.
///
/// Returns `None` when a server shutdown or an unobservable peer abandons the
/// handler while one of its push frames is blocked. The tokens are taken once
/// per response rather than per select pass, because the actor keeps the only
/// other copy; the grace deadline is rebuilt per frame so it measures idleness
/// rather than the time the whole batch has taken.
pub(super) async fn run_handler_with_pushes<Resp, S, K, F>(
    ctx: &mut ResponseContext<'_, S, K, F>,
    call: impl Future<Output = Resp>,
    close_mode: fn(&Resp) -> Option<CloseMode>,
    close_slot: Option<DeferredSlot>,
) -> io::Result<Option<(Resp, Instant)>>
where
    S: Serializer + Send + Sync,
    K: Sink<F::Frame, Error = io::Error> + Unpin + Send,
    F: FrameCodec,
{
    let shutdown = ctx.actor.shutdown_token();
    let unobserved = ctx.actor.unobserved_token();
    let bounds = PushWriteContext {
        shutdown: &shutdown,
        unobserved: &unobserved,
        grace: ctx.actor.peer_closed_grace(),
        diagnostics: push_diagnostics(ctx),
    };
    let mut flow = HandlerFlow {
        lanes_open: ctx.actor.has_open_push_lanes(),
        delivered_push: false,
    };
    let watching_close = close_slot.is_some();
    let mut handler = HandlerRun {
        call: std::pin::pin!(call),
        finished: None,
        finished_at: None,
        close_mode,
        close_slot,
        watching_close,
    };
    loop {
        match run_step(ctx, &mut handler, &mut flow, &bounds).await? {
            LoopStep::Response(response, finished_at) => {
                return Ok(Some((response, finished_at)));
            }
            LoopStep::Abandoned => return Ok(None),
            LoopStep::Continue => flow.delivered_push = true,
        }
    }
}

/// How much of the run's push delivery has happened so far.
struct HandlerFlow {
    /// Whether any lane can still produce frames.
    lanes_open: bool,
    /// Whether this run has already written at least one push batch.
    ///
    /// A run that has written a batch is being kept alive by its own pushes,
    /// so shutdown must be observed before it takes another one. A run that has
    /// not is an ordinary handler execution, which the connection loop leaves
    /// to finish so its response can still be delivered during a graceful
    /// drain.
    delivered_push: bool,
}

/// What the handler/push loop must do after one pass.
enum LoopStep<Resp> {
    /// The handler finished, so its response ends the run.
    ///
    /// The instant is when the handler returned, which is the start of any
    /// close deadline the response carries.
    Response(Resp, Instant),
    /// A push write was abandoned, so the connection must stop.
    Abandoned,
    /// Keep draining the lanes and polling the handler.
    Continue,
}

/// Run one pass: wait for lanes or the handler, then write what arrived.
async fn run_step<Resp, S, K, F>(
    ctx: &mut ResponseContext<'_, S, K, F>,
    handler: &mut HandlerRun<'_, impl Future<Output = Resp>>,
    flow: &mut HandlerFlow,
    bounds: &PushWriteContext<'_>,
) -> io::Result<LoopStep<Resp>>
where
    S: Serializer + Send + Sync,
    K: Sink<F::Frame, Error = io::Error> + Unpin + Send,
    F: FrameCodec,
{
    let pending = match wait_for_batch(ctx, handler, flow, bounds).await {
        LaneBatch::Response(response) => {
            return Ok(LoopStep::Response(response, Instant::now()));
        }
        LaneBatch::Abandoned => return Ok(LoopStep::Abandoned),
        LaneBatch::Frames(pending) => pending,
    };
    if write_batch(ctx, pending, handler, bounds).await? == PushWrite::Abandoned {
        return Ok(LoopStep::Abandoned);
    }
    Ok(finished_step(handler))
}

/// Report a response the handler produced while a push write was pending.
///
/// The response is taken only once the frames already drawn from the lane are
/// written, so a queued push is never lost behind a finishing handler.
fn finished_step<Resp>(handler: &mut HandlerRun<'_, impl Future<Output = Resp>>) -> LoopStep<Resp> {
    let Some(response) = handler.finished.take() else {
        return LoopStep::Continue;
    };
    let finished_at = handler.finished_at.unwrap_or_else(Instant::now);
    LoopStep::Response(response, finished_at)
}

/// Either the next batch of queued pushes, or the handler's response.
enum LaneBatch<T, Resp> {
    /// Frames taken from a lane, in write order, with the lane they came from.
    Frames(PendingPushes<T>),
    /// The handler finished before any lane produced output.
    Response(Resp),
    /// Shutdown ended the run while its own pushes were keeping it alive.
    Abandoned,
}

/// Wait for queued pushes, falling back to awaiting the handler.
///
/// A lane that closes is dropped from the set. Once every lane is closed the
/// handler is the only thing left that can end the run, so it is awaited
/// directly rather than raced against queues that will never produce again.
///
/// A run that has already written a push batch also observes shutdown here. A
/// handler that keeps pushing small frames otherwise renews the run forever:
/// each write completes before the write's own shutdown arm can run, and the
/// connection loop does not interrupt an active dispatch, so `drained()` would
/// never complete. The shutdown arm sits after the handler, so a response that
/// is ready first is still returned.
async fn wait_for_batch<Resp, S, K, F>(
    ctx: &mut ResponseContext<'_, S, K, F>,
    handler: &mut HandlerRun<'_, impl Future<Output = Resp>>,
    flow: &mut HandlerFlow,
    bounds: &PushWriteContext<'_>,
) -> LaneBatch<F::Frame, Resp>
where
    S: Serializer + Send + Sync,
    K: Sink<F::Frame, Error = io::Error> + Unpin + Send,
    F: FrameCodec,
{
    loop {
        if !flow.lanes_open {
            return LaneBatch::Response(handler.poll_while_running().await);
        }
        let watch = handler.close_slot.clone();
        let watching = handler.is_watching_close();
        let mut close_published = false;
        tokio::select! {
            biased;
            response = handler.poll_while_running() => return LaneBatch::Response(response),
            () = slot_filled(watch.as_ref()), if watching => {
                // Recorded after the select releases its borrows: the handler
                // future holds a mutable borrow for the whole select.
                close_published = true;
            }
            () = bounds.shutdown.cancelled(), if flow.delivered_push => {
                // Queued pushes are dropped rather than flushed once the
                // connection stops, and the handler is abandoned with them.
                ctx.actor.discard_push_lanes();
                flow.lanes_open = false;
                return LaneBatch::Abandoned;
            }
            received = ctx.actor.next_pushes() => {
                if let Some(frames) = received {
                    return LaneBatch::Frames(frames);
                }
                flow.lanes_open = false;
            }
        }
        if close_published {
            handler.record_route_close(&mut *ctx.actor);
        }
    }
}

/// Write one batch of pushed frames while the handler keeps being polled.
///
/// Returns as soon as a write is abandoned, because the connection stops and
/// the remaining frames in the batch can no longer be delivered.
async fn write_batch<Resp, S, K, F>(
    ctx: &mut ResponseContext<'_, S, K, F>,
    pending: PendingPushes<F::Frame>,
    handler: &mut HandlerRun<'_, impl Future<Output = Resp>>,
    bounds: &PushWriteContext<'_>,
) -> io::Result<PushWrite>
where
    S: Serializer + Send + Sync,
    K: Sink<F::Frame, Error = io::Error> + Unpin + Send,
    F: FrameCodec,
{
    // The priority belongs to this batch, so it is attached to a copy of the
    // run-wide terms rather than stored back into them.
    let terms = PushWriteContext {
        diagnostics: push_diagnostics(ctx).with_priority(pending.priority),
        ..*bounds
    };
    for frame in pending.frames {
        if write_push_watching(ctx, frame, handler, &terms).await? == PushWrite::Abandoned {
            return Ok(PushWrite::Abandoned);
        }
    }
    Ok(PushWrite::Written)
}

/// Identity this connection reports when it abandons a push write.
const fn push_diagnostics<S, K, F>(ctx: &ResponseContext<'_, S, K, F>) -> PushWriteDiagnostics
where
    S: Serializer + Send + Sync,
    K: Sink<F::Frame, Error = io::Error> + Unpin,
    F: FrameCodec,
{
    PushWriteDiagnostics::new(ctx.actor.connection_id(), ctx.actor.peer_addr())
}

/// The handler future plus a response it produced during a push write.
///
/// A push write can block on a peer that stopped reading while the peer is
/// still observed, so the handler keeps being polled during the write. Once it
/// completes, its response is stored here and the future is never polled
/// again, because polling a completed future is not allowed.
struct HandlerRun<'a, Fut: Future> {
    /// Handler future, polled until it completes.
    call: Pin<&'a mut Fut>,
    /// Response captured when the handler finished during a push write.
    finished: Option<Fut::Output>,
    /// When the response was captured, which starts any close deadline.
    finished_at: Option<Instant>,
    /// Reads the close a response asks for, if any.
    ///
    /// A function pointer keeps the run independent of the response type, so
    /// the connection can record a handler's close as soon as it is produced
    /// rather than after a blocked push write finishes.
    close_mode: fn(&Fut::Output) -> Option<CloseMode>,
    /// Slot a route handler publishes its response through.
    ///
    /// The handler's response exists here as soon as the route service builds
    /// it, even while post-handler middleware still runs, so its close can be
    /// recorded before the chain returns.
    close_slot: Option<DeferredSlot>,
    /// Whether the slot's close has yet to be recorded.
    watching_close: bool,
}

impl<Fut: Future> HandlerRun<'_, Fut> {
    /// Resolve with the handler's response unless it already finished.
    ///
    /// The future stays pending once the response is stored, so this can stay
    /// one arm of a `select!` without polling the completed handler again.
    async fn poll_while_running(&mut self) -> Fut::Output {
        if self.finished.is_some() {
            return std::future::pending().await;
        }
        self.call.as_mut().await
    }

    /// Whether a route handler's close has yet to be recorded.
    const fn is_watching_close(&self) -> bool { self.watching_close }

    /// Record the close a route handler published behind its middleware.
    ///
    /// The slot is filled by the route service as soon as the handler returns,
    /// so this bounds middleware that is still awaiting. An immediate close is
    /// left for delivery, because it delivers its reply in full.
    fn record_route_close<P>(
        &mut self,
        actor: &mut ConnectionActor<Envelope, ErasedProtocolError, P>,
    ) where
        P: FrameLike + CorrelatableFrame + Packet,
    {
        if !self.watching_close {
            return;
        }
        self.watching_close = false;
        let close = self.close_slot.as_ref().and_then(DeferredSlot::close);
        actor.close_after_reply_started(close);
    }
}

/// Wait for a route handler's published response, if a slot exists.
async fn slot_filled(slot: Option<&DeferredSlot>) {
    match slot {
        Some(slot) => slot.filled().await,
        None => std::future::pending().await,
    }
}

/// Terms governing a push write made while a handler runs.
///
/// Grouped because a write is bounded and reported together: the two tokens
/// and the grace decide whether it is abandoned, and the diagnostics decide how
/// that abandonment is reported.
#[derive(Clone, Copy)]
struct PushWriteContext<'a> {
    /// Token cancelled when the server must stop.
    shutdown: &'a CancellationToken,
    /// Token cancelled once the peer can no longer be observed.
    unobserved: &'a CancellationToken,
    /// How long an unobservable peer may take to accept one frame.
    grace: Duration,
    /// Identity reported if the write is abandoned.
    diagnostics: PushWriteDiagnostics,
}

/// Whether a push write let the connection keep serving its peer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PushWrite {
    /// The frame reached the transport.
    Written,
    /// The push was abandoned; the connection must stop.
    Abandoned,
}

/// Write one drained push frame while continuing to poll the handler.
///
/// A peer that is still observed can stop reading without closing, and the
/// transport write then waits for its receive window. Awaiting that write alone
/// would stop polling the handler until the server stops, so a handler timeout
/// or recovery path could not run. The write is therefore raced against the
/// handler: a response it produces first is stored, and the write still runs to
/// completion or to one of its bounds, because dropping an unfinished frame
/// write and reusing the transport would truncate the frame stream.
async fn write_push_watching<S, K, F, Fut>(
    ctx: &mut ResponseContext<'_, S, K, F>,
    frame: F::Frame,
    handler: &mut HandlerRun<'_, Fut>,
    terms: &PushWriteContext<'_>,
) -> io::Result<PushWrite>
where
    S: Serializer + Send + Sync,
    K: Sink<F::Frame, Error = io::Error> + Unpin + Send,
    F: FrameCodec,
    Fut: Future,
{
    let started = Instant::now();
    // The transport is borrowed field by field so the actor stays available:
    // a close the handler asks for is recorded while this write is still
    // blocked, so its deadline can preempt the write through the connection
    // loop rather than starting once the write happens to finish.
    let ResponseContext {
        serializer,
        codec,
        sink,
        pipeline,
        actor,
    } = ctx;
    let mut frame_sink = ActorFrameSink::new(*serializer, *codec, &mut **sink, &mut **pipeline);
    let writing = frame_sink.send_push(frame);
    tokio::pin!(writing);
    let deadline = grace_after_observation(terms.unobserved, terms.grace);
    tokio::pin!(deadline);
    let watch = handler.close_slot.clone();
    loop {
        let watching = handler.is_watching_close();
        let mut close_published = false;
        let response = tokio::select! {
            biased;
            // A ready write is preferred, matching the actor's own rule: output
            // the transport would take must not be discarded for a bound that
            // has already fired.
            result = &mut writing => {
                result?;
                return Ok(PushWrite::Written);
            }
            response = handler.poll_while_running() => Some(response),
            () = slot_filled(watch.as_ref()), if watching => {
                close_published = true;
                None
            }
            () = terms.shutdown.cancelled() => {
                terms.diagnostics.record_abandonment(
                    PushWriteAbandonReason::Shutdown,
                    started.elapsed(),
                );
                return Ok(PushWrite::Abandoned);
            }
            () = &mut deadline => {
                terms.diagnostics.record_abandonment(
                    PushWriteAbandonReason::IdleGraceExpired,
                    started.elapsed(),
                );
                return Ok(PushWrite::Abandoned);
            }
        };
        if close_published {
            handler.record_route_close(&mut **actor);
        }
        if let Some(pending) = response {
            handler.finished_at = Some(Instant::now());
            // Only a graceful request is recorded here. Its deadline must
            // start now so the loop can bound this blocked write; an immediate
            // close is applied after the reply is delivered, because an
            // immediate close still delivers its reply in full.
            let mode = (handler.close_mode)(&pending);
            if matches!(mode, Some(CloseMode::Graceful { .. })) {
                (**actor).close_after_reply(mode);
            }
            handler.finished = Some(pending);
        }
    }
}

/// Deadline that starts only once the peer can no longer be observed.
///
/// Graceful drain lets a response finish after the peer half-closes, but a peer
/// that also stopped reading can hold a write open forever. The grace starts
/// when observation ends rather than when the write starts, because a peer
/// still watching deserves the time it takes to accept the frame. The timer is
/// therefore built only after the token is cancelled: a deadline created
/// earlier would already be part-way through its interval, or past it.
pub(super) async fn grace_after_observation(unobserved: &CancellationToken, grace: Duration) {
    unobserved.cancelled().await;
    tokio::time::sleep(grace).await;
}
