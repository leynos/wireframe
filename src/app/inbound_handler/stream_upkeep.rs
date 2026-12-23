//! Per-step upkeep the connection loop runs before it waits for work.
//!
//! Each step first settles what the connection already owes: a body whose
//! chunk admission has stalled, assemblies that expired or were evicted under
//! memory pressure, and messages parked behind a body that has since finished.
//! Every one of them can produce a reply, so each goes through the
//! peer-observed dispatch path.
//!
//! The upkeep lives apart from [`super::stream_dispatch`] so that module stays
//! the state machine — which event arrived and what it means — within the
//! repository's module limit.

use std::io;

use futures::{Sink, Stream};
use tokio::time::Instant;

use super::{
    super::{
        envelope::{Envelope, Packet},
        frame_handling::Dispatch,
        recovery_codec::DecodedItem,
    },
    stream_actions::{apply_memory_pressure, expire_finished_assemblies},
    stream_dispatch::Connection,
    stream_handles::LoopState,
    stream_observed::ObservedAction,
    stream_types::STALLED_BODY_BOUND,
};
use crate::{
    codec::FrameCodec,
    frame::FrameMetadata,
    message::{DecodeWith, EncodeWith},
    request::QueuedBytes,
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
    /// Fail a body whose chunk admission has been stalled past the bound.
    ///
    /// A chunk that cannot clear admission keeps the loop off the reader, so
    /// nothing else ends the wait when the handler never reads: the buffered
    /// frame cannot be dispatched until the chunk settles, and the chunk
    /// cannot settle while the handler declines to take it. Abandoning the
    /// body is what lets the loop reach the peer again, and it is bounded by
    /// [`STALLED_BODY_BOUND`] rather than by one admission wait, so a handler
    /// that pauses keeps its upload.
    ///
    /// The reply the abandoned body may still produce is forwarded through the
    /// peer-observed path, because it can stream for an unbounded time.
    ///
    /// Returns `true` when the connection must stop.
    pub(super) async fn fail_stalled_body(
        &mut self,
        state: &mut LoopState<'_>,
        queued: QueuedBytes,
        now: Instant,
    ) -> io::Result<bool> {
        if !state.streams.stall_expired_at(STALLED_BODY_BOUND, now) {
            return Ok(false);
        }
        // Reported before the body is failed: failing it tears the exchange
        // down, and the identity is gone by then.
        state.streams.report_stall(now);
        let reason = io::Error::new(
            io::ErrorKind::TimedOut,
            "request body admission made no progress within the stall bound",
        );
        let dispatch = self
            .dispatch_observed(state, queued, ObservedAction::FailBody(reason))
            .await?;
        Ok(dispatch == Dispatch::Stop)
    }

    /// Apply the memory budget, then act on any assembly that has expired.
    ///
    /// Purged inside the handle scope and acted on after it: the reply an
    /// expired body produces may stream for an unbounded time, so it is written
    /// through the peer-observed path where the reader stays reachable.
    ///
    /// Returns `true` when the connection must stop.
    pub(super) async fn expire_bodies(
        &mut self,
        state: &mut LoopState<'_>,
        queued: QueuedBytes,
    ) -> io::Result<bool> {
        // Bodies a quarantine pause evicted are failed here, like a timed purge.
        let mut expired = std::mem::take(&mut self.inbound.evicted_streams);
        {
            let mut handles = self.handles(queued.clone());
            apply_memory_pressure(state, &mut handles).await?;
            expired.extend(expire_finished_assemblies(&mut handles));
        }
        if expired.is_empty() {
            return Ok(false);
        }
        let dispatch = self
            .dispatch_observed(state, queued, ObservedAction::Expire(expired))
            .await?;
        Ok(dispatch == Dispatch::Stop)
    }

    /// Dispatch parked messages once the live slot is free.
    ///
    /// Returns `true` when the connection must stop.
    pub(super) async fn drain_parked(
        &mut self,
        state: &mut LoopState<'_>,
        queued: QueuedBytes,
    ) -> io::Result<bool> {
        if state.streams.is_live() {
            return Ok(false);
        }
        let dispatch = self
            .dispatch_observed(state, queued, ObservedAction::Drain)
            .await?;
        Ok(dispatch == Dispatch::Stop)
    }
}
