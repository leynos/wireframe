//! Watching the read half while a body chunk waits for admission.
//!
//! Admission is decided against a byte budget that only the handler can free,
//! so a chunk can wait for as long as the handler declines to take it. Waiting
//! without reading would hide a peer that has already gone away, and the
//! connection would then outlive it with its handler, its queued bytes and its
//! server drain still held.
//!
//! The wait lives apart from [`super::stream_dispatch`] because the loop's
//! state machine and the actions it schedules together outgrew the
//! repository's module limit.

use std::{io, time::Duration};

use futures::{Sink, Stream};
use tokio::time::Instant;

use super::{
    super::{
        envelope::{Envelope, Packet},
        recovery_codec::DecodedItem,
    },
    stream_actions::{AdmissionStep, drive_pending_admission},
    stream_dispatch::Connection,
    stream_handles::{ChunkBudget, LoopState},
    stream_types::{AdmissionWait, Event, STALLED_BODY_BOUND},
};
use crate::{
    codec::FrameCodec,
    frame::FrameMetadata,
    message::{DecodeWith, EncodeWith},
    message_assembler::MessageAssemblyState,
    request::QueuedBytes,
    serializer::Serializer,
};

/// Which half of a pending-admission wait settled first.
///
/// The two are kept apart because they mean different things: an admission is
/// a decision about the live body, while a read event ends or continues the
/// connection's frame exchange.
enum Watch<T> {
    /// The chunk admission reached a decision.
    Admission(AdmissionStep),
    /// The read half produced an event first.
    Read(Event<T>),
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
    /// Drive the slot's in-flight chunk admission while the read half stays
    /// observed.
    ///
    /// A chunk that cannot be admitted keeps the loop off the reader: the byte
    /// budget stays saturated for as long as the handler declines to take its
    /// chunk, so a peer that leaves meanwhile would go unnoticed and the
    /// connection would outlive it. The read half is therefore watched for the
    /// end of the exchange, and a settled event ends the step through the same
    /// path a frame read outside an admission takes.
    ///
    /// An arriving frame is kept for the next step rather than dispatched here.
    /// A continuation offered while its own chunk is still queued is refused as
    /// an abandoned body, so the frame must wait until the admission settles.
    ///
    /// The budget is measured on every drive, not when the chunk was queued:
    /// bytes retained elsewhere can only be released between drives, and the
    /// step that expires assemblies may just have released them.
    pub(super) async fn drive_admission(
        &mut self,
        state: &mut LoopState<'_>,
        queued: QueuedBytes,
        now: Instant,
    ) -> io::Result<AdmissionWait<F::Frame>> {
        // A pending admission means the slot is live, so the parked drain
        // cannot run in this step. Driving it first keeps the drain outside
        // this borrow scope, where the reader stays reachable.
        if !state.streams.has_pending_send() {
            return Ok(AdmissionWait::Continue);
        }
        let budget = {
            let handles = self.handles(queued);
            ChunkBudget::measure(&handles, &state.parked)
        };
        // A single drive is capped by what remains of the stall bound as well
        // as by the connection wait: the bound is checked between drives, so a
        // long read timeout would otherwise let one drive hide a body whose
        // handler never reads.
        let remaining = state.streams.stall_remaining_at(STALLED_BODY_BOUND, now);
        // An assembly deadline inside the drive must end it too, so a partial
        // message is still evicted at its expiry while a chunk waits for
        // admission. The next step's expiry sweep does the purging.
        let expiry_remaining = expiry_wait(
            self.inbound
                .message_assembly
                .as_ref()
                .and_then(MessageAssemblyState::next_expiry),
            now,
        );
        let wait = admission_wait(self.wait, remaining, expiry_remaining);
        // A frame already buffered ends direct observation: the reader is
        // deliberately not polled again until that frame is dispatched, so
        // only the admission or a server shutdown can settle this step. A
        // stall that lasts past the bound is reported by
        // `ConnectionStreams::stall_expired`, which the loop checks before it
        // drives the admission.
        if self.inbound.pending.is_some() {
            #[cfg(test)]
            record_buffered_drive();
            let shutdown = self.shutdown;
            let settled = tokio::select! {
                biased;
                settled = drive_pending_admission(state, wait, budget) => settled,
                // The read half cannot observe a shutdown while a frame is
                // buffered, so the token is raced here rather than waited out.
                () = shutdown.cancelled() => {
                    return Ok(AdmissionWait::Peer(Event::Shutdown));
                }
            };
            return Ok(settle_admission(settled));
        }
        let settled = {
            let read_timeout_ms = self.ctx.read_timeout_ms;
            let close = self.close;
            tokio::select! {
                biased;
                settled = drive_pending_admission(state, wait, budget) => {
                    Watch::Admission(settled)
                }
                // A graceful close stops inbound reading mid-admission; the
                // chunk settles under the close deadline on a later step.
                () = close.drain_requested() => {
                    Watch::Admission(AdmissionStep::Continue)
                }
                event = self.read_frame(read_timeout_ms) => Watch::Read(event),
            }
        };
        Ok(match settled {
            // The admission won the race, so no read was in flight and the
            // buffered frame cannot have changed.
            Watch::Admission(step) => settle_admission(step),
            Watch::Read(Event::Frame(Ok(Some(frame)))) => {
                // The read half reports a decoded item, so the buffer keeps the
                // item and the recovery decision is made when it is dispatched.
                self.inbound.pending = Some(DecodedItem::Frame(frame));
                self.inbound.pending_since = Some(Instant::now());
                AdmissionWait::Continue
            }
            // A read timeout is the loop's ordinary wake-up, so it resumes the
            // admission rather than ending anything.
            Watch::Read(Event::Tick) => AdmissionWait::Continue,
            Watch::Read(event) => AdmissionWait::Peer(event),
        })
    }
}

/// Translate a settled chunk admission into the loop's next action.
///
/// A chunk still queued when the wait expired resumes the wait: the next step
/// drives the admission again, after re-checking shutdown, expiry and the
/// memory budget, and the stall it accumulates is what eventually ends a body
/// whose handler never reads.
///
/// Not a `const fn`: `AdmissionStep` carries an owned reply, whose destructor
/// cannot be evaluated at compile time.
fn settle_admission<T>(settled: AdmissionStep) -> AdmissionWait<T> {
    match settled {
        AdmissionStep::Handler(outcome) => AdmissionWait::Handler(outcome),
        // A settled admission and an expired wait both continue the loop.
        AdmissionStep::Continue => AdmissionWait::Continue,
    }
}

#[cfg(test)]
thread_local! {
    /// Admission drives that waited with a frame already buffered.
    ///
    /// The read half is not polled again in that branch, so a test can use
    /// this count to prove it exercised the drive's own bounds rather than the
    /// reader's independently bounded wait.
    static BUFFERED_DRIVES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Record one admission drive that waited with a buffered frame.
#[cfg(test)]
fn record_buffered_drive() { BUFFERED_DRIVES.with(|count| count.set(count.get() + 1)); }

/// Number of admission drives this thread has run with a buffered frame.
#[cfg(test)]
pub(super) fn buffered_drives() -> usize { BUFFERED_DRIVES.with(std::cell::Cell::get) }

/// Remaining wait until the next assembly expiry, measured on `now`'s clock.
///
/// The state records its deadlines with [`std::time::Instant`], so each is
/// converted to `now`'s clock before subtracting. A fresh clock reading would
/// mix domains with the wait that consumes this duration.
pub(super) fn expiry_wait(
    next_expiry: Option<std::time::Instant>,
    now: Instant,
) -> Option<Duration> {
    next_expiry.map(|at| Instant::from_std(at).saturating_duration_since(now))
}

/// Shortest bound for one admission drive.
///
/// The drive ends at whichever comes first: the connection wait, what remains
/// of the stall bound, or the next assembly expiry. Including the expiry keeps
/// a partial message leaving at its deadline while a chunk waits for
/// admission; the loop's next step performs the sweep.
pub(super) fn admission_wait(
    connection_wait: Duration,
    stall_remaining: Duration,
    expiry_remaining: Option<Duration>,
) -> Duration {
    let wait = connection_wait.min(stall_remaining);
    expiry_remaining.map_or(wait, |expiry| wait.min(expiry))
}
