//! Shutdown handling for the connection actor.

use log::info;

use super::{ConnectionActor, multi_packet::MultiPacketTerminationReason, state::ActorState};
use crate::{
    app::Packet,
    correlation::CorrelatableFrame,
    hooks::ConnectionProtocol,
    push::FrameLike,
};

impl<F, E, P> ConnectionActor<F, E, P>
where
    F: FrameLike + CorrelatableFrame + Packet,
    E: std::fmt::Debug,
    P: FrameLike,
{
    /// Begin shutdown once cancellation has been observed.
    pub(super) fn process_shutdown(&mut self, state: &mut ActorState) {
        state.start_shutdown();
        self.start_shutdown(state);
    }

    /// Close all receivers and mark streaming sources as closed if present.
    pub(super) fn start_shutdown(&mut self, state: &mut ActorState) {
        self.close_push_lanes();
        // A response abandoned by shutdown owes no follow-ups.
        self.pending_follow_ups.clear();

        // Check if multi-packet is active before shutdown clears it
        let was_multi_packet = self.active_output.is_multi_packet();
        let result = self.active_output.shutdown();

        if result.source_closed {
            state.mark_closed();
        }
        if was_multi_packet {
            self.log_multi_packet_closure(
                MultiPacketTerminationReason::Shutdown,
                result.correlation_id,
            );
        }
        if result.call_on_command_end {
            // Shutdown emits no frames of its own, but the completion hook
            // still runs only after the loop has flushed whatever it produced.
            self.defer_command_end();
        }
    }

    /// Handle a closed multi-packet channel by emitting the protocol terminator
    /// and notifying hooks.
    pub(super) fn handle_multi_packet_closed(
        &mut self,
        reason: MultiPacketTerminationReason,
        state: &mut ActorState,
        out: &mut Vec<F>,
    ) {
        let result = self.active_output.close_multi_packet();
        self.log_multi_packet_closure(reason, result.correlation_id);
        state.mark_closed();
        let terminator = self
            .protocol
            .as_mut()
            .and_then(ConnectionProtocol::stream_end_frame);
        if let Some(frame) = terminator {
            self.emit_multi_packet_frame(frame, out);
            self.after_low();
        }
        // Follow-ups belong after the terminator and before the completion
        // hook, so they join the same buffered batch.
        self.emit_pending_follow_ups(out);
        self.active_output.clear();
        // The terminator and follow-ups were just buffered for the sink;
        // completion follows their successful writes.
        self.defer_command_end();
    }

    /// Log a stream termination with severity matching its cancellation cause.
    pub(super) fn log_multi_packet_closure(
        &self,
        reason: MultiPacketTerminationReason,
        correlation_id: Option<u64>,
    ) {
        use log::warn;
        let message = "multi-packet stream closed";
        match reason {
            MultiPacketTerminationReason::Disconnected => warn!(
                "{message}: reason={}, connection_id={:?}, peer={:?}, correlation_id={:?}",
                reason, self.connection_id, self.peer_addr, correlation_id,
            ),
            _ => info!(
                "{message}: reason={}, connection_id={:?}, peer={:?}, correlation_id={:?}",
                reason, self.connection_id, self.peer_addr, correlation_id,
            ),
        }
    }
}
