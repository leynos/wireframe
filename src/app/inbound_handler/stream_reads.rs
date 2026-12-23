//! Waiting on the next unit of work for a streaming connection.
//!
//! The loop races four sources: queued pushes, the live handler resolving, the
//! inactivity deadline, and the inbound read. Keeping that race here leaves
//! [`super::stream_dispatch`] as the decision of what a settled event means,
//! while this module owns how the wait is composed and how a read outcome is
//! classified.
//!
//! The reader, the sink, and the actor are borrowed separately, so the push
//! lanes and the read half are polled by the same select without borrowing the
//! whole connection. A frame buffered during dispatch is served first, and the
//! reader gets one non-blocking attempt after each push batch, so an inbound
//! frame waits behind at most one batch.

use std::{
    future::{self, Future},
    io,
};

use bytes::Bytes;
use futures::{Sink, Stream};
use tokio_util::sync::CancellationToken;

use super::{
    super::{
        envelope::{Envelope, Packet},
        recovery_codec::DecodedItem,
    },
    frames::{InboundFrames, NextFrame},
    recovery::{RecoveryCoordinator, resolve_read_item},
    stream_active::ActiveStream,
    stream_dispatch::Connection,
    stream_handles::LoopState,
    stream_pushes::push_event,
    stream_types::Event,
};
use crate::{
    codec::FrameCodec,
    connection::ConnectionActor,
    frame::FrameMetadata,
    hooks::ErasedProtocolError,
    inactivity::{self, InactivityTimer},
    message::{DecodeWith, EncodeWith},
    serializer::Serializer,
};

impl<S, E, R, K, F> Connection<'_, S, E, R, K, F>
where
    S: Serializer + FrameMetadata<Frame = Envelope> + Send + Sync,
    E: Packet,
    R: Stream<Item = io::Result<DecodedItem<F::Frame>>> + Unpin,
    K: Sink<F::Frame, Error = io::Error> + Unpin + Send,
    F: FrameCodec,
    Envelope: DecodeWith<S> + EncodeWith<S>,
{
    /// Await the next unit of work for this connection.
    ///
    /// Three sources are raced in one biased select: queued pushes, the live
    /// handler resolving, and the inbound read. Pushes win ties, matching the
    /// connection actor's own priority ordering, so a queued push is not held
    /// behind a client that keeps its socket busy. Two rules bound that bias: a
    /// frame buffered during dispatch is served first, and after each push
    /// batch the reader gets one non-blocking attempt, so an inbound frame
    /// waits behind at most one batch.
    pub(super) async fn next_event(&mut self, state: &mut LoopState<'_>) -> Event<F::Frame> {
        let read_timeout_ms = self.ctx.read_timeout_ms;
        let shutdown = self.shutdown;
        // A close requested while the step's upkeep ran must stop the probe
        // below from reading a frame the connection will never serve.
        if self.is_closing() {
            return Event::CloseRequested;
        }
        // The probe is the reader's turn, so it is spent whether or not it
        // produces a frame.
        if std::mem::take(&mut state.serve_read_first) {
            let probe = self.inbound.try_next(self.reader).await;
            return match probe {
                Ok(NextFrame::TimedOut) => self.await_event(state, read_timeout_ms).await,
                Ok(next) => frame_event(next, self.inbound, &mut self.recovery, shutdown).await,
                Err(error) => Event::Frame(Err(error)),
            };
        }
        self.await_event(state, read_timeout_ms).await
    }

    /// Race the push lanes, the live handler, and the inbound read.
    ///
    /// The reader, the sink, and the actor are borrowed separately here, so a
    /// push lane and the read half are polled by the same select without
    /// borrowing the whole connection.
    async fn await_event(
        &mut self,
        state: &mut LoopState<'_>,
        read_timeout_ms: u64,
    ) -> Event<F::Frame> {
        let Connection {
            reader,
            inbound,
            actor,
            recovery,
            inactivity,
            ..
        } = self;
        let shutdown = self.shutdown;
        let push_lanes_open = actor.has_open_push_lanes();
        let closing = self.close.drain_requested();
        // A buffered frame is dispatched before the deadline is judged, so the
        // deadline is left out of a race the buffered frame must win.
        let deadline = inactivity.as_mut().filter(|_| inbound.pending.is_none());
        let read = read_event(
            inbound,
            reader,
            recovery,
            ReadBounds::new(read_timeout_ms, shutdown).with_inactivity(deadline),
        );
        let work = WorkSources {
            active: state.streams.active.as_mut(),
            push_lanes_open,
        };
        race_event(actor, work, closing, read).await
    }

    /// Read the next inbound frame and classify it for the loop.
    pub(super) async fn read_frame(&mut self, read_timeout_ms: u64) -> Event<F::Frame> {
        read_event(
            &mut *self.inbound,
            &mut *self.reader,
            &mut self.recovery,
            ReadBounds::new(read_timeout_ms, self.shutdown),
        )
        .await
    }
}

/// The bounds that end one inbound read.
///
/// A read waits for a frame only up to the idle timeout, because a silence must
/// still purge expired state, and it is abandoned as soon as the server stops.
/// They travel together so a caller cannot apply one without the other. A read
/// in the idle race also ends when the inactivity deadline passes.
struct ReadBounds<'a> {
    /// Maximum interval to wait for the next inbound frame.
    timeout_ms: u64,
    /// Server shutdown signal; cancelling it ends the read.
    shutdown: &'a CancellationToken,
    /// Inactivity deadline that ends the wait for the transport, when one is
    /// configured and no frame is already buffered.
    inactivity: Option<&'a mut InactivityTimer>,
}

impl<'a> ReadBounds<'a> {
    /// Bound one read by `timeout_ms` and by `shutdown`.
    const fn new(timeout_ms: u64, shutdown: &'a CancellationToken) -> Self {
        Self {
            timeout_ms,
            shutdown,
            inactivity: None,
        }
    }

    /// Also end the wait for the transport when `inactivity` expires.
    const fn with_inactivity(mut self, inactivity: Option<&'a mut InactivityTimer>) -> Self {
        self.inactivity = inactivity;
        self
    }
}

/// The connection's own sources of work, raced against the inbound read.
struct WorkSources<'a, 'conn> {
    /// The live streaming exchange, when a request body owns the slot.
    active: Option<&'a mut ActiveStream<'conn>>,
    /// Whether any push lane can still produce frames.
    push_lanes_open: bool,
}

/// Race a close request, queued pushes, the live handler, and the inbound read.
///
/// The handler branch is part of every race rather than a second select: with
/// no live exchange its future never resolves, and the select waits on the
/// other two exactly as it would with the branch omitted. Keeping one race
/// means the ordering that favours pushes cannot drift between the two cases.
///
/// A requested graceful close wins the race outright. It stops the loop from
/// taking another push batch or another frame, and the frames still queued
/// are written by the close itself. The inactivity deadline is not a branch
/// here: [`read_event`] races it against the transport read alone.
async fn race_event<Fr, C, D>(
    actor: &mut ConnectionActor<Envelope, ErasedProtocolError, Fr>,
    work: WorkSources<'_, '_>,
    closing: C,
    read: D,
) -> Event<Fr>
where
    Fr: Send + 'static,
    C: Future<Output = ()>,
    D: Future<Output = Event<Fr>>,
{
    let WorkSources {
        active,
        push_lanes_open,
    } = work;
    tokio::select! {
        biased;
        () = closing => Event::CloseRequested,
        pushes = actor.next_pushes(), if push_lanes_open => push_event(pushes),
        outcome = poll_live(active) => Event::Handler(outcome),
        event = read => event,
    }
}

/// Poll the live handler, or wait forever when no body is live.
///
/// The never-ready future is what lets one race cover both cases: it occupies
/// the handler branch so the select never reports an exchange that is not
/// there.
async fn poll_live(active: Option<&mut ActiveStream<'_>>) -> Option<Bytes> {
    match active {
        Some(live) => live.poll_handler().await,
        None => future::pending().await,
    }
}

/// Wait for the reader, then classify what it produced.
///
/// The wait also ends when the bounds carry an inactivity deadline that
/// passes first.
async fn read_event<R, Fr>(
    inbound: &mut InboundFrames<DecodedItem<Fr>, Fr>,
    reader: &mut R,
    recovery: &mut RecoveryCoordinator<'_>,
    bounds: ReadBounds<'_>,
) -> Event<Fr>
where
    R: Stream<Item = io::Result<DecodedItem<Fr>>> + Unpin,
{
    let ReadBounds {
        timeout_ms,
        shutdown,
        inactivity,
    } = bounds;
    // The deadline is raced against the wait for the transport and nothing
    // after it, ahead of the read so a peer that keeps its socket busy without
    // completing a message cannot hold it back. Once an item has been read,
    // resolving it may hold the connection in a decoder quarantine, and an
    // expiry that dropped this future there would cut the quarantine short.
    let next = tokio::select! {
        biased;
        () = inactivity::expired(inactivity) => return Event::InactivityDue,
        next = inbound.next_frame(reader, timeout_ms, shutdown) => next,
    };
    match next {
        Ok(ready) => frame_event(ready, inbound, recovery, shutdown).await,
        Err(error) => Event::Frame(Err(error)),
    }
}

/// Classify one read outcome for the loop.
///
/// A shutdown that arrives during the read closes it, so it is reported as a
/// stop rather than as a peer EOF: the peer may still be connected. A decoder
/// failure is resolved by [`resolve_read_item`]: a discarded or quarantined
/// failure resumes the read as an ordinary wake-up, and only a disconnect ends
/// the connection, with the decoder's own error.
async fn frame_event<T>(
    next: NextFrame<DecodedItem<T>>,
    inbound: &mut InboundFrames<DecodedItem<T>, T>,
    recovery: &mut RecoveryCoordinator<'_>,
    shutdown: &CancellationToken,
) -> Event<T> {
    match next {
        NextFrame::Ready(item) => {
            match resolve_read_item(item, inbound, recovery, shutdown).await {
                Ok(Some(frame)) => Event::Frame(Ok(Some(frame))),
                Ok(None) => Event::Tick,
                Err(error) => Event::Frame(Err(error)),
            }
        }
        NextFrame::Closed if shutdown.is_cancelled() => Event::Shutdown,
        NextFrame::Closed => Event::Frame(Ok(None)),
        NextFrame::TimedOut => Event::Tick,
    }
}

#[cfg(test)]
#[path = "stream_reads_tests.rs"]
mod tests;
