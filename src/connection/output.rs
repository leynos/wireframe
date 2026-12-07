//! Active output source types for the connection actor.

use super::multi_packet::MultiPacketContext;
use crate::response::FrameStream;

/// Active output source for the connection actor.
///
/// At most one output source can be active at a time. This enum makes the
/// mutual exclusion compile-time enforced rather than runtime-asserted, and it
/// keeps the frames a source owes after its terminator with that source, so
/// replacing, closing or abandoning the source discards them.
pub(super) enum ActiveOutput<F, E> {
    /// No output source is active.
    None,
    /// A streaming response is active.
    Response {
        /// Frames produced by the stream.
        stream: FrameStream<F, E>,
        /// Frames written after the stream's terminator.
        follow_ups: Vec<F>,
    },
    /// A multi-packet channel is active.
    MultiPacket {
        /// Correlation and channel state for the source.
        context: MultiPacketContext<F>,
        /// Frames written after the channel's terminator.
        follow_ups: Vec<F>,
    },
}

/// Result of shutting down an active output source.
pub(super) struct ShutdownResult {
    /// Correlation ID of the multi-packet context, if any.
    pub(super) correlation_id: Option<u64>,
    /// Whether the source should be marked as closed in `ActorState`.
    pub(super) source_closed: bool,
    /// Whether `on_command_end` hook should be called.
    pub(super) call_on_command_end: bool,
}

/// Result of closing an active multi-packet channel.
pub(super) struct MultiPacketCloseResult {
    /// Correlation ID of the multi-packet context, if any.
    pub(super) correlation_id: Option<u64>,
}

/// Eligible active output source for the next poll.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum AvailableOutput {
    /// No active output may be polled.
    None,
    /// The multi-packet channel may be polled.
    MultiPacket,
    /// The response stream may be polled.
    Response,
}

/// Availability of event sources polled by the connection actor.
#[derive(Clone, Copy)]
pub(super) struct EventAvailability {
    /// Whether an urgent queue can currently be polled.
    pub(super) high: bool,
    /// Whether a best-effort queue can currently be polled.
    pub(super) low: bool,
    /// Which mutually exclusive output source may be polled.
    pub(super) output: AvailableOutput,
}

impl<F, E> ActiveOutput<F, E> {
    /// Build a streaming output that owes `follow_ups` after its terminator.
    pub(super) const fn response(stream: FrameStream<F, E>, follow_ups: Vec<F>) -> Self {
        Self::Response { stream, follow_ups }
    }

    /// Build a multi-packet output that owes `follow_ups` after its terminator.
    pub(super) const fn multi_packet(context: MultiPacketContext<F>, follow_ups: Vec<F>) -> Self {
        Self::MultiPacket {
            context,
            follow_ups,
        }
    }

    /// Identify the output source eligible for polling before shutdown.
    pub(super) const fn available_output(&self, is_shutting_down: bool) -> AvailableOutput {
        if is_shutting_down {
            return AvailableOutput::None;
        }
        match self {
            Self::None => AvailableOutput::None,
            Self::Response { .. } => AvailableOutput::Response,
            Self::MultiPacket { .. } => AvailableOutput::MultiPacket,
        }
    }

    /// Returns `true` if a streaming response is active.
    pub(super) const fn is_response(&self) -> bool { matches!(self, Self::Response { .. }) }

    /// Returns `true` if a multi-packet channel is active.
    pub(super) const fn is_multi_packet(&self) -> bool { matches!(self, Self::MultiPacket { .. }) }

    /// Returns a mutable reference to the multi-packet context if active.
    pub(super) const fn multi_packet_mut(&mut self) -> Option<&mut MultiPacketContext<F>> {
        match self {
            Self::MultiPacket { context, .. } => Some(context),
            _ => Option::None,
        }
    }

    /// Take the frames the active source still owes after its terminator.
    ///
    /// Taking them means a second close emits nothing, and replacing or
    /// clearing the output drops any frames that were not taken.
    pub(super) fn take_follow_ups(&mut self) -> Vec<F> {
        match self {
            Self::Response { follow_ups, .. } | Self::MultiPacket { follow_ups, .. } => {
                std::mem::take(follow_ups)
            }
            Self::None => Vec::new(),
        }
    }

    /// Clears the response stream, leaving `None` in its place.
    ///
    /// Frames the cleared stream still owed are dropped with it.
    pub(super) fn clear_response(&mut self) {
        if self.is_response() {
            *self = Self::None;
        }
    }

    /// Perform shutdown cleanup and return the result.
    ///
    /// This takes ownership of the active output, closes any receivers, and
    /// returns metadata needed by the caller to complete shutdown handling.
    /// Frames the source still owed are dropped with it.
    pub(super) fn shutdown(&mut self) -> ShutdownResult {
        match std::mem::replace(self, Self::None) {
            Self::MultiPacket { mut context, .. } => {
                let correlation_id = context.correlation_id();
                let source_closed = context.channel_mut().is_some_and(|rx| {
                    rx.close();
                    true
                });
                ShutdownResult {
                    correlation_id,
                    source_closed,
                    call_on_command_end: true,
                }
            }
            Self::Response { .. } => ShutdownResult {
                correlation_id: None,
                source_closed: true,
                call_on_command_end: false,
            },
            Self::None => ShutdownResult {
                correlation_id: None,
                source_closed: false,
                call_on_command_end: false,
            },
        }
    }

    /// Begin closing a multi-packet channel.
    ///
    /// This closes the receiver and returns the correlation ID for logging,
    /// but does NOT clear the context yet. The caller must call `clear()` after
    /// emitting any terminator frames that need correlation IDs applied.
    pub(super) fn close_multi_packet(&mut self) -> MultiPacketCloseResult {
        let correlation_id = self.multi_packet_mut().and_then(|ctx| ctx.correlation_id());
        if let Self::MultiPacket { context, .. } = self
            && let Some(rx) = context.channel_mut()
        {
            rx.close();
        }
        MultiPacketCloseResult { correlation_id }
    }

    /// Clear the active output to `None`.
    pub(super) fn clear(&mut self) { *self = Self::None; }
}
