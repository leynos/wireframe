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

use std::{future::Future, io};

use futures::{Sink, Stream};
use tokio::time::Instant;
use tracing::debug;

use super::{
    super::{
        envelope::{Envelope, Packet},
        frame_handling::Dispatch,
        recovery_codec::DecodedItem,
    },
    close_drain::{CloseDeadline, write_accepted_pushes},
    preemption::{DiscardReporting, Preemption, close_preemption, record_preemption},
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
    frame::FrameMetadata,
    message::{DecodeWith, EncodeWith},
    serializer::Serializer,
};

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
    run_until_preempted_with_at(
        run,
        PreemptBounds {
            close,
            drain,
            discards,
        },
        Instant::now(),
    )
    .await
}

/// The state a preempted run records against.
///
/// Grouped so the instant-taking variant takes one bound rather than the
/// close, drain, and discard reporting as separate positional arguments.
pub(super) struct PreemptBounds<'a> {
    /// The connection's own close control.
    pub(super) close: &'a CloseControl,
    /// Server-wide drain signal.
    pub(super) drain: &'a DrainSignal,
    /// Where discarded frames are reported.
    pub(super) discards: DiscardReporting,
}

/// Drive the loop until it returns or a close preempts it.
///
/// `started` is the instant elapsed reporting counts from, so a caller that
/// already read the clock does not force a second, hidden read.
async fn run_until_preempted_with_at<R>(
    run: R,
    bounds: PreemptBounds<'_>,
    started: Instant,
) -> io::Result<()>
where
    R: Future<Output = io::Result<()>>,
{
    let PreemptBounds {
        close,
        drain,
        discards,
    } = bounds;
    if let Some(preemption) = preempting_run(run, close, drain).await? {
        record_preemption(discards, close, preemption, started);
    }
    Ok(())
}

/// Drive the loop until it returns or a close preempts it.
///
/// Control flow only: the cause of a preemption is returned to the caller,
/// which records it. `None` means the loop finished on its own.
async fn preempting_run<R>(
    run: R,
    close: &CloseControl,
    drain: &DrainSignal,
) -> io::Result<Option<Preemption>>
where
    R: Future<Output = io::Result<()>>,
{
    tokio::pin!(run);
    let mut drain_forwarded = false;
    let preemption = loop {
        tokio::select! {
            biased;
            // Preemption is decided before the loop is polled again. Once an
            // immediate close is accepted or a deadline has passed, the loop
            // must not get another poll in which a blocked write could resume
            // or a new request could start.
            // The server drain is checked first so its deadline wins a tie
            // with the forwarded close deadline; attribution follows the
            // deadline that expired. The branch precondition is evaluated
            // once, so an abort accepted while the task was suspended cannot
            // disable this arm; classify at the break instead.
            () = drain.expired(), if drain_forwarded => break close_after_drain(close),
            () = close.preempted() => break close_preemption(close),
            // Forwarded before the loop is polled too, so the step that would
            // have started the next request finds the close already recorded.
            deadline = drain.requested(), if !drain_forwarded => {
                drain_forwarded = true;
                match deadline {
                    Some(at) => forward_drain(close, at),
                    // The token is cancelled only after the deadline is
                    // stored; a request without one is treated as already
                    // expired so the connection cannot outlive the stop.
                    None => break Preemption::ServerDrain,
                }
            }
            outcome = &mut run => return outcome.map(|()| None),
        }
    };
    Ok(Some(preemption))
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

/// Classify the preemption once a forwarded drain's deadline expires.
///
/// An abort accepted while the task was suspended keeps its own cause even
/// though the drain's deadline also passed.
fn close_after_drain(close: &CloseControl) -> Preemption {
    if close.is_aborting() {
        Preemption::ImmediateClose
    } else {
        Preemption::ServerDrain
    }
}

/// Turn a server drain into a graceful close of this connection.
fn forward_drain(close: &CloseControl, deadline: Instant) {
    // An attached control cannot refuse the request, and a connection that is
    // already closing keeps the close it has.
    let request = close.request_drain_by(deadline);
    crate::metrics::close::record_request_result(
        crate::metrics::close::CloseRequestKind::Graceful,
        request,
    );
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
    /// Whether a close of either kind has been requested for this connection.
    ///
    /// An immediate close must stop the next step and dispatch boundary too,
    /// not only preempt the loop: a handler can request it through its push
    /// handle and still return an ordinary response in the same poll.
    pub(super) fn is_closing(&self) -> bool { self.close.is_closing() }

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
    /// future when it passes. A server stop interrupts both the terminal
    /// handler wait and a write that would block.
    ///
    /// # Errors
    ///
    /// Returns the transport error raised while writing a queued frame.
    pub(super) async fn close_gracefully(&mut self, state: &mut LoopState<'_>) -> io::Result<Step> {
        // The control-flow unit reports whether a drain ran and whether it
        // reached the transport; this boundary records that evidence.
        if let Some(flushed) = self.drain_admitted(state).await? {
            if flushed {
                self.close.record_flushed();
            }
            debug!(
                stage = "connection_close",
                flushed, "graceful close finished draining accepted output"
            );
        }
        Ok(Step::Closed)
    }

    /// Carry out a graceful close for the output already admitted.
    ///
    /// Returns whether a completed drain reached the transport, or `None` when
    /// a stop, an immediate close, or an abandoned reply ended the exchange
    /// before the drain.
    async fn drain_admitted(&mut self, state: &mut LoopState<'_>) -> io::Result<Option<bool>> {
        // A stop that arrives together with the close request takes
        // precedence, exactly as it does at the top of every step: a stopped
        // connection does not wait for a handler.
        if self.shutdown.is_cancelled() {
            state.streams.abort();
            return Ok(None);
        }
        // An immediate close cancels the remaining work; only a graceful close
        // drains output the connection had already accepted.
        if self.close.is_aborting() {
            state.streams.abort();
            return Ok(None);
        }
        // A stop that lands during the terminal wait must end it at once: the
        // wait can otherwise hold the connection for the whole close window.
        let stopped = {
            let shutdown = self.shutdown;
            tokio::select! {
                biased;
                () = shutdown.cancelled() => true,
                exchange = self.finish_live_exchange(state) => {
                    if exchange? == Dispatch::Stop {
                        return Ok(None);
                    }
                    false
                }
            }
        };
        if stopped {
            state.streams.abort();
            return Ok(None);
        }
        let serializer = self.ctx.serializer;
        let codec = self.ctx.codec;
        let shutdown = self.shutdown;
        // The deadline sources are borrowed before the disjoint field borrows
        // below and re-read at the transport boundary.
        let deadline = CloseDeadline::new(self.close, self.drain);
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
            write_accepted_pushes(&mut transport, &mut **actor, shutdown, deadline).await?
        };
        Ok(Some(flushed))
    }

    /// Let a streaming handler admitted before the close finish and reply.
    ///
    /// The handler normally waits only one read timeout for a body that has
    /// ended; here it may use what remains of the close's deadline, the same
    /// bound a buffered handler has.
    async fn finish_live_exchange(&mut self, state: &mut LoopState<'_>) -> io::Result<Dispatch> {
        if !state.streams.is_live() {
            return Ok(Dispatch::Continue);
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

#[cfg(test)]
#[path = "connection_close_tests.rs"]
mod tests;
