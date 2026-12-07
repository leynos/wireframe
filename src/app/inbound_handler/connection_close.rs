//! Carrying out a requested close on the connection that owns the transport.
//!
//! A close is requested from outside the connection task — through a push
//! handle, the session registry, a response that closes after its reply, or a
//! server drain — and recorded in the connection's
//! [`CloseControl`](crate::close::CloseControl). This module is where the
//! connection task acts on it, in two places:
//!
//! - [`run_until_preempted`] wraps the whole connection loop. An immediate close, or a graceful
//!   close whose deadline has passed, drops the loop future. The loop detaches no task, so dropping
//!   it cancels a handler that never returns and a write to a peer that stopped reading alike. That
//!   is what bounds an immediate close without the loop having to observe it at every await.
//! - [`Connection::close_gracefully`] runs inside the loop, at a step boundary, once a graceful
//!   close is requested. Work already in flight has finished by then, so only the frames the
//!   connection accepted earlier remain to be written.
//!
//! A server drain is bridged here too: it becomes a graceful close of this
//! connection, bounded by the server's deadline.

use std::{future::Future, io, sync::Arc};

use futures::{Sink, Stream};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::debug;

use super::{
    super::{
        envelope::{Envelope, Packet},
        frame_handling::Dispatch,
        recovery_codec::DecodedItem,
    },
    push_service::PushTransport,
    stream_dispatch::Connection,
    stream_handles::LoopState,
    stream_observed::ObservedAction,
    stream_pushes::push_diagnostics,
    stream_types::Step,
};
use crate::{
    close::{CloseControl, DrainSignal},
    codec::FrameCodec,
    connection::{ConnectionActor, write_before_bound},
    frame::FrameMetadata,
    hooks::ErasedProtocolError,
    message::{DecodeWith, EncodeWith},
    metrics::{
        PushWriteAbandonReason,
        close::{ClosePreemptionCause, inc_close_preemption},
    },
    serializer::Serializer,
};

/// Why the connection loop was dropped before it returned.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Preemption {
    /// An immediate close was requested, or a graceful close ran out of time.
    CloseRequest,
    /// The server's drain deadline passed.
    ServerDrain,
}

impl Preemption {
    /// Stable label used in structured diagnostics.
    const fn as_str(self) -> &'static str {
        match self {
            Self::CloseRequest => "close_request",
            Self::ServerDrain => "server_drain",
        }
    }
}

/// Drive the connection loop until it returns or a close preempts it.
///
/// A preempted connection ends cleanly: the close was asked for, so it is not
/// an error, and it takes precedence over whatever the loop would have
/// reported from one more poll. Dropping `run` releases everything the loop
/// held, and the caller drops the transport next.
///
/// A requested server drain is forwarded to `close` as a graceful close, so
/// the loop itself observes one close control however the close was asked
/// for. The server's deadline is watched here as well, because a connection
/// already draining under a later deadline of its own keeps that deadline.
pub(super) async fn run_until_preempted_with<R>(
    run: R,
    close: &CloseControl,
    drain: &DrainSignal,
    discards: DiscardReporting,
) -> io::Result<()>
where
    R: Future<Output = io::Result<()>>,
{
    tokio::pin!(run);
    let started = std::time::Instant::now();
    let mut drain_forwarded = false;
    let preemption = loop {
        tokio::select! {
            biased;
            // Preemption is decided before the loop is polled again. Once an
            // immediate close is accepted or a deadline has passed, the loop
            // must not get another poll in which a blocked write could resume
            // or a new request could start.
            () = close.preempted() => break Preemption::CloseRequest,
            () = drain.expired(), if drain_forwarded => break Preemption::ServerDrain,
            // Forwarded before the loop is polled too, so the step that would
            // have started the next request finds the close already recorded.
            deadline = drain.requested(), if !drain_forwarded => {
                drain_forwarded = true;
                forward_drain(close, deadline);
            }
            outcome = &mut run => return outcome,
        }
    };
    inc_close_preemption(match preemption {
        Preemption::CloseRequest => ClosePreemptionCause::CloseRequest,
        Preemption::ServerDrain => ClosePreemptionCause::ServerDrain,
    });
    // Marked before the snapshot: a server drain can preempt on an earlier
    // deadline than the connection's own close, so the phase alone would still
    // admit a producer that enters the gate after this point.
    close.refuse_pushes();
    report_discarded(discards, close, started);
    debug!(
        stage = "connection_close",
        cause = preemption.as_str(),
        "connection work cancelled by a close request"
    );
    Ok(())
}

/// Drive the loop with no discard diagnostics.
///
/// The unit tests exercise preemption without a server connection, so there is
/// no identity to attach to a discarded-frame report.
#[cfg(test)]
pub(super) async fn run_until_preempted<R>(
    run: R,
    close: &CloseControl,
    drain: &DrainSignal,
) -> io::Result<()>
where
    R: std::future::Future<Output = io::Result<()>>,
{
    run_until_preempted_with(
        run,
        close,
        drain,
        DiscardReporting {
            diagnostics: crate::app::PushWriteDiagnostics::new(None, None),
            gate: crate::push::queues::seal::new_gate(),
        },
    )
    .await
}

/// How and where a preempting close reports the frames it discarded.
#[derive(Clone)]
pub(super) struct DiscardReporting {
    /// Identity attached to the bounded warning and counter.
    pub(super) diagnostics: crate::app::PushWriteDiagnostics,
    /// Gate ordering the snapshot with a producer's final check and send.
    pub(super) gate: Arc<crate::push::queues::seal::SealGate>,
}

impl DiscardReporting {
    /// Gather the reporting inputs from the connection's actor.
    ///
    /// The actor owns both the connection's identity and the gate its push
    /// producers use, so a caller that has the actor needs no separate
    /// plumbing to report a preemption.
    pub(super) fn from_actor<F>(
        actor: &ConnectionActor<Envelope, ErasedProtocolError, F::Frame>,
    ) -> Self
    where
        F: FrameCodec,
    {
        Self {
            diagnostics: push_diagnostics::<F>(actor),
            gate: actor.seal_gate(),
        }
    }
}

/// Report accepted frames a preempting close dropped before the writer ran.
///
/// The writer takes the same count when it observes the deadline first, so
/// each frame is reported once.
fn report_discarded(
    reporting: DiscardReporting,
    close: &CloseControl,
    started: std::time::Instant,
) {
    let DiscardReporting { diagnostics, gate } = reporting;
    // The gate orders this snapshot with a producer's final check and send: a
    // producer that has passed its check either completes before the count is
    // taken, or observes the refused phase under the gate and does not send.
    let _gate = crate::push::queues::seal::enter(&gate);
    let discarded = close.take_undelivered();
    if discarded > 0 && close.is_aborting() {
        diagnostics.record_close_immediate(started.elapsed(), discarded);
    } else if discarded > 0 {
        diagnostics.record_close_deadline(started.elapsed(), discarded);
    }
}

/// Turn a server drain into a graceful close of this connection.
fn forward_drain(close: &CloseControl, deadline: Instant) {
    // An attached control cannot refuse the request, and a connection that is
    // already closing keeps the close it has.
    let request = close.request_drain_by(deadline);
    debug!(
        stage = "connection_close",
        ?request,
        "server drain forwarded to the connection"
    );
}

impl<S, E, R, K, F> Connection<'_, S, E, R, K, F>
where
    S: Serializer + FrameMetadata<Frame = Envelope> + Send + Sync,
    E: Packet,
    R: Stream<Item = io::Result<DecodedItem<F::Frame>>> + Unpin,
    K: Sink<F::Frame, Error = io::Error> + Unpin + Send,
    F: FrameCodec,
    Envelope: DecodeWith<S> + EncodeWith<S>,
{
    /// Whether a graceful close has been requested for this connection.
    pub(super) fn is_closing(&self) -> bool { self.close.drain_deadline().is_some() }

    /// Stop reading, write the frames already accepted, and end the loop.
    ///
    /// Called at a step boundary or from the idle wait, so a buffered handler
    /// and the reply it owed have already finished. What remains is work
    /// already admitted, input that will never be served, and output that was
    /// accepted earlier:
    ///
    /// - a streaming handler that is still running was admitted before the close, so it is allowed
    ///   to finish and its reply is written. A body still arriving is ended with an error first,
    ///   because the frames that would complete it are no longer read;
    /// - requests parked behind that body were never started and are discarded with the loop state;
    /// - the push lanes are sealed and the frames they hold are written, so a producer told its
    ///   push was accepted still has it delivered, while a later push is refused.
    ///
    /// The close's own deadline is the bound throughout: the handler may use
    /// what remains of it, and the caller's [`run_until_preempted`] drops this
    /// future when it passes. The server stop token still abandons a write
    /// that would block.
    ///
    /// # Errors
    ///
    /// Returns the transport error raised while writing a queued frame.
    pub(super) async fn close_gracefully(&mut self, state: &mut LoopState) -> io::Result<Step> {
        // A stop that arrives together with the close request takes
        // precedence, exactly as it does at the top of every step: a stopped
        // connection does not wait for a handler.
        if self.shutdown.is_cancelled() {
            state.streams.abort();
            return Ok(Step::Closed);
        }
        if self.finish_live_exchange(state).await? == Dispatch::Stop {
            // The reply was abandoned mid-frame, so nothing may follow it.
            return Ok(Step::Closed);
        }
        let serializer = self.ctx.serializer;
        let codec = self.ctx.codec;
        let shutdown = self.shutdown;
        let flushed = {
            let Connection {
                sink,
                inbound,
                actor,
                ..
            } = self;
            let mut transport = PushTransport {
                serializer,
                codec,
                sink,
                pipeline: &mut inbound.pipeline,
                diagnostics: push_diagnostics::<F>(&**actor),
            };
            write_accepted_pushes(
                &mut transport,
                &mut **actor,
                shutdown,
                self.close.drain_deadline(),
            )
            .await?
        };
        if flushed {
            self.close.record_flushed();
        }
        debug!(
            stage = "connection_close",
            flushed, "graceful close finished draining accepted output"
        );
        Ok(Step::Closed)
    }

    /// Let a streaming handler admitted before the close finish and reply.
    ///
    /// The handler normally waits only one read timeout for a body that has
    /// ended; here it may use what remains of the close's deadline, the same
    /// bound a buffered handler has.
    async fn finish_live_exchange(&mut self, state: &mut LoopState) -> io::Result<Dispatch> {
        if !state.streams.is_live() {
            return Ok(Dispatch::Continue);
        }
        if let Some(deadline) = self.close.drain_deadline() {
            self.wait = deadline.saturating_duration_since(Instant::now());
        }
        let reason = io::Error::new(
            io::ErrorKind::ConnectionAborted,
            "connection is closing before the request body completed",
        );
        let queued = state.streams.queued();
        self.dispatch_terminal(state, queued, ObservedAction::FailBody(reason))
            .await
    }
}

/// Seal the push lanes and write the frames they already hold.
///
/// Returns whether every frame reached the transport. A server stop abandons a
/// write that would block, exactly as it does for any other push, and the
/// frames behind it are dropped.
///
/// Unlike the drain that follows a peer's half-close, no idle grace applies:
/// the caller asked for this close and gave it a deadline, so that deadline —
/// enforced by [`run_until_preempted`] — is the bound, and a slow but reading
/// peer keeps the whole of it.
pub(super) async fn write_accepted_pushes<S, K, F>(
    transport: &mut PushTransport<'_, S, K, F>,
    actor: &mut ConnectionActor<Envelope, ErasedProtocolError, F::Frame>,
    shutdown: &CancellationToken,
    deadline: Option<Instant>,
) -> io::Result<bool>
where
    S: Serializer + Send + Sync,
    K: Sink<F::Frame, Error = io::Error> + Unpin + Send,
    F: FrameCodec,
{
    let pending = actor.take_pending_pushes();
    let diagnostics = transport.diagnostics.with_priority(pending.priority);
    let mut remaining = pending.frames.len();
    for frame in pending.frames {
        let started = Instant::now();
        let write = transport.write(frame);
        let bound = write_before_bound(write, shutdown, until_close(deadline)).await?;
        if !bound.is_finished() {
            if bound.is_grace_expired() {
                record_deadline_discards::<F>(diagnostics, actor, started, remaining);
            } else {
                diagnostics.record_abandonment(PushWriteAbandonReason::Shutdown, started.elapsed());
            }
            return Ok(false);
        }
        actor.accepted_frame_written();
        remaining = remaining.saturating_sub(1);
    }
    Ok(true)
}

/// Report the frames a close deadline discarded and count them once.
fn record_deadline_discards<F>(
    diagnostics: crate::app::PushWriteDiagnostics,
    actor: &ConnectionActor<Envelope, ErasedProtocolError, F::Frame>,
    started: Instant,
    remaining: usize,
) where
    F: FrameCodec,
{
    let discarded = actor.take_undelivered_frames().max(remaining);
    if discarded > 0 {
        diagnostics.record_close_deadline(started.elapsed(), discarded);
    }
}

/// Complete when the close deadline passes, or never when there is none.
async fn until_close(deadline: Option<Instant>) {
    match deadline {
        Some(at) => {
            // A deadline that has already passed must abandon the write on
            // this poll rather than after a timer tick, so a preempting close
            // cannot drop the loop before the frames are reported.
            if at > Instant::now() {
                tokio::time::sleep_until(at).await;
            }
        }
        None => std::future::pending().await,
    }
}

#[cfg(test)]
#[path = "connection_close_tests.rs"]
mod tests;
