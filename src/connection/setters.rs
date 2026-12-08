//! Accessors and mutators for the actor's output sources and runtime policy.
//!
//! These setters are generic over the push frame type so the server can drive
//! an actor whose queued frames differ from its response frames. They live
//! beside the actor definition rather than inside it to keep each module
//! focused and within the project's file-size budget. The accessors beside them
//! expose the same policy to the app layer's own writes, so a push batch
//! written by the inbound loop is bounded exactly like the actor's output.

use std::{net::SocketAddr, sync::Arc, time::Duration};

use tokio::{sync::mpsc, time::Instant};
use tokio_util::sync::CancellationToken;

#[cfg(test)]
use super::grace::GraceTimer;
use super::{
    ActiveOutput,
    ConnectionActor,
    ConnectionStateError,
    FairnessConfig,
    multi_packet::MultiPacketContext,
};
use crate::{
    app::Packet,
    close::{CloseControl, CloseError, CloseMode, CloseRequest},
    correlation::CorrelatableFrame,
    fragment::{FragmentationConfig, Fragmenter},
    push::FrameLike,
    response::FrameStream,
    session::ConnectionId,
};

impl<F, E, P> ConnectionActor<F, E, P>
where
    F: FrameLike + CorrelatableFrame + Packet,
    E: std::fmt::Debug,
    P: FrameLike,
{
    /// Set or replace the current streaming response.
    ///
    /// # Errors
    ///
    /// Returns [`ConnectionStateError::MultiPacketActive`] if a multi-packet
    /// channel is currently active.
    pub fn set_response(
        &mut self,
        stream: Option<FrameStream<F, E>>,
    ) -> Result<(), ConnectionStateError> {
        if self.active_output.is_multi_packet() {
            return Err(ConnectionStateError::MultiPacketActive);
        }
        // Assigning the output drops any frames the previous one still owed.
        self.active_output = stream.map_or_else(
            || ActiveOutput::None,
            |installed| ActiveOutput::response(installed, Vec::new()),
        );
        Ok(())
    }

    /// Set a streaming response that owes `follow_ups` after its terminator.
    ///
    /// The response installer splits a composition before installation, so the
    /// follow-ups reach the actor already separated from the reply. Replacing
    /// the output drops any frames the previous one owed.
    ///
    /// # Errors
    ///
    /// Returns [`ConnectionStateError::MultiPacketActive`] if a multi-packet
    /// channel is currently active.
    pub(super) fn set_response_with_follow_ups(
        &mut self,
        stream: FrameStream<F, E>,
        follow_ups: Vec<F>,
    ) -> Result<(), ConnectionStateError> {
        if self.active_output.is_multi_packet() {
            return Err(ConnectionStateError::MultiPacketActive);
        }
        self.active_output = ActiveOutput::response(stream, follow_ups);
        Ok(())
    }

    /// Set or replace the current multi-packet response channel.
    ///
    /// # Errors
    ///
    /// Returns [`ConnectionStateError::ResponseActive`] if a response stream is
    /// currently active.
    pub fn set_multi_packet(
        &mut self,
        channel: Option<mpsc::Receiver<F>>,
    ) -> Result<(), ConnectionStateError> {
        self.set_multi_packet_with_correlation(channel, None)
    }

    /// Set or replace the current multi-packet response channel and stamp correlation identifiers.
    ///
    /// # Errors
    ///
    /// Returns [`ConnectionStateError::ResponseActive`] if a response stream is
    /// currently active.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use tokio::sync::mpsc;
    /// # use tokio_util::sync::CancellationToken;
    /// # use wireframe::{connection::ConnectionActor, push::PushQueues};
    /// # let (queues, handle) = PushQueues::<u8>::builder()
    /// #     .high_capacity(1)
    /// #     .low_capacity(1)
    /// #     .build()
    /// #     .expect("failed to build PushQueues");
    /// # let shutdown = CancellationToken::new();
    /// # let mut actor: ConnectionActor<u8> = ConnectionActor::new(queues, handle, None, shutdown);
    /// # let (_tx, rx) = mpsc::channel(4);
    /// actor.set_multi_packet_with_correlation(Some(rx), Some(7))?;
    /// # Ok::<(), wireframe::connection::ConnectionStateError>(())
    /// ```
    pub fn set_multi_packet_with_correlation(
        &mut self,
        channel: Option<mpsc::Receiver<F>>,
        correlation_id: Option<u64>,
    ) -> Result<(), ConnectionStateError> {
        if self.active_output.is_response() {
            return Err(ConnectionStateError::ResponseActive);
        }
        // Assigning the output drops any frames the previous one still owed.
        self.active_output = channel.map_or_else(
            || ActiveOutput::None,
            |rx| {
                let mut ctx = MultiPacketContext::new();
                ctx.install(Some(rx), correlation_id);
                ActiveOutput::multi_packet(ctx, Vec::new())
            },
        );
        Ok(())
    }

    /// Set a multi-packet channel that owes `follow_ups` after its terminator.
    ///
    /// The response installer splits a composition before installation, so the
    /// follow-ups reach the actor already separated from the channel.
    ///
    /// # Errors
    ///
    /// Returns [`ConnectionStateError::ResponseActive`] if a response stream is
    /// currently active.
    pub(super) fn set_multi_packet_with_follow_ups(
        &mut self,
        channel: mpsc::Receiver<F>,
        correlation_id: Option<u64>,
        follow_ups: Vec<F>,
    ) -> Result<(), ConnectionStateError> {
        if self.active_output.is_response() {
            return Err(ConnectionStateError::ResponseActive);
        }
        let mut ctx = MultiPacketContext::new();
        ctx.install(Some(channel), correlation_id);
        self.active_output = ActiveOutput::multi_packet(ctx, follow_ups);
        Ok(())
    }
}

impl<F, E, P> ConnectionActor<F, E, P> {
    /// Replace the low-priority queue used for tests.
    pub fn set_low_queue(&mut self, queue: Option<mpsc::Receiver<P>>) { self.low_rx = queue; }

    /// Get a clone of the shutdown token used by the actor.
    #[must_use]
    pub fn shutdown_token(&self) -> CancellationToken { self.shutdown.clone() }

    /// Identifier the server allocated for this connection, when it has one.
    ///
    /// The inbound loop writes queued pushes itself, so it needs the same
    /// identity the actor reports to correlate an abandonment with the
    /// connection that produced it. A standalone actor has no identity.
    #[must_use]
    pub(crate) const fn connection_id(&self) -> Option<ConnectionId> { self.connection_id }

    /// Peer address of the accepted socket, when the transport reported one.
    ///
    /// A listener-only actor has none, so callers must treat the absence as
    /// normal rather than as a missing connection.
    #[must_use]
    pub(crate) const fn peer_addr(&self) -> Option<SocketAddr> { self.peer_addr }

    /// Token cancelled when the inbound loop stops observing the peer.
    ///
    /// The loop cancels it per dispatch once it can no longer poll the read
    /// half. A write the loop owns can then apply the same bound the actor
    /// applies to its own waits instead of waiting on a peer nobody watches.
    #[must_use]
    pub(crate) fn unobserved_token(&self) -> CancellationToken { self.peer_closed.clone() }

    /// Idle grace that bounds output once the peer can no longer be observed.
    ///
    /// A caller that owns its own write takes the interval from here so one
    /// grace policy governs the whole connection. It must start the deadline
    /// when observation ends, not when the write starts, so this exposes the
    /// duration rather than a ready-made deadline; tests shorten it through
    /// [`Self::set_peer_closed_grace`].
    #[must_use]
    pub(crate) const fn peer_closed_grace(&self) -> Duration { self.peer_closed_grace }
}

impl<F, E, P> ConnectionActor<F, E, P>
where
    F: FrameLike + CorrelatableFrame + Packet,
    E: std::fmt::Debug,
    P: FrameLike,
{
    /// Replace the fairness configuration.
    pub const fn set_fairness(&mut self, fairness: FairnessConfig) {
        self.fairness.set_config(fairness);
    }

    /// Enable transparent fragmentation for outbound frames.
    ///
    /// When configured, frames that exceed `fragment_payload_cap` are split
    /// into multiple fragments carrying a standard fragment header inside the
    /// payload. Callers continue to enqueue complete frames; fragmentation
    /// occurs just before hooks and metrics are applied.
    pub const fn enable_fragmentation(&mut self, config: FragmentationConfig) {
        self.fragmenter = Some(Fragmenter::new(config.fragment_payload_cap));
    }

    /// Override the idle grace used once the peer can no longer be observed.
    ///
    /// The server keeps [`PEER_CLOSED_RESPONSE_GRACE`]; tests pass a short
    /// grace and a paused clock to prove that a stalled response is cancelled
    /// without waiting for the production deadline.
    ///
    /// [`PEER_CLOSED_RESPONSE_GRACE`]: super::PEER_CLOSED_RESPONSE_GRACE
    pub(crate) const fn set_peer_closed_grace(&mut self, grace: Duration) {
        self.peer_closed_grace = grace;
    }

    /// Choose whether a shutdown signal abandons a response being driven.
    ///
    /// The default keeps the direct actor contract, where a cancelled shutdown
    /// token stops the drive before the next frame is written. A server
    /// connection disables it so that ADR-014's graceful drain still delivers a
    /// response to a peer that is reading; shutdown then bounds only the writes
    /// that cannot make progress.
    pub(crate) const fn set_abandon_response_on_shutdown(&mut self, abandon: bool) {
        self.abandon_response_on_shutdown = abandon;
    }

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
    pub(crate) fn accepted_frame_written(&self) {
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
    pub(crate) fn take_undelivered_frames(&self) -> usize {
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
        self.close
            .as_ref()
            .map_or(Err(CloseError::Unattached), |control| {
                control.request_drain_by(at).map(Some)
            })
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
        let Some(mode) = requested else {
            return Ok(None);
        };
        // The caller decides what an unrecordable close means; a server
        // connection always carries a control, so a refusal there is a defect.
        self.close
            .as_ref()
            .map_or(Err(CloseError::Unattached), |close| {
                close.request(mode).map(Some)
            })
    }

    /// Whether the connection this actor serves has been asked to close.
    ///
    /// Work that has not started must not start once this is true: a graceful
    /// close writes only what the connection had already accepted.
    pub(crate) fn is_closing(&self) -> bool {
        self.close.as_ref().is_some_and(|close| close.is_closing())
    }

    /// Replace the deadline source that enforces the idle grace.
    ///
    /// Production keeps the ambient Tokio clock. A test installs a deadline it
    /// fires by hand, so cancellation is proved to happen when the grace
    /// expires rather than merely eventually.
    #[cfg(test)]
    pub(crate) fn set_grace_timer(&mut self, timer: Arc<dyn GraceTimer>) {
        self.grace_timer = timer;
    }
}
