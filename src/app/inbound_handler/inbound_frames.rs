//! Construction of one connection's inbound frame buffer.
//!
//! The buffer pairs the framed pipeline with the assembly state and the
//! deadline the read path arms. Keeping the inputs in a named bundle makes the
//! two budgets — the codec's frame length and the assembly limits — explicit
//! at the point where the state is built.

use super::frames::InboundFrames;
use crate::{
    app::{
        codec_driver::FramePipeline,
        frame_handling,
        memory_budgets::MemoryBudgets,
        message_assembly_config::MessageAssemblyConfig,
        recovery_codec::DecodedItem,
    },
    codec::FrameCodec,
    hooks::{ErasedProtocolError, ProtocolHooks},
    message_assembler::MessageAssembler,
};

/// Inputs the inbound frame buffer is built from.
pub(super) struct BoundState<'a, F>
where
    F: FrameCodec,
{
    /// Fragmentation settings used to initialize the frame pipeline.
    pub(super) fragmentation: Option<crate::fragment::FragmentationConfig>,
    /// Protocol hooks applied to every outbound frame on this connection.
    pub(super) protocol_hooks: ProtocolHooks<F::Frame, ErasedProtocolError>,
    /// Optional assembler consulted while handling frames.
    pub(super) message_assembler: Option<&'a dyn MessageAssembler>,
    /// Largest frame the negotiated codec accepts.
    pub(super) requested_frame_length: usize,
    /// Byte budgets the connection enforces while reading.
    pub(super) effective_budgets: MemoryBudgets,
    /// Explicit message-assembly limits; unset fields keep derived defaults.
    pub(super) message_assembly: MessageAssemblyConfig,
}

/// Build the inbound buffer and its assembly state for one connection.
pub(super) fn build_inbound_frames<F>(
    state: BoundState<'_, F>,
) -> InboundFrames<DecodedItem<F::Frame>, F::Frame>
where
    F: FrameCodec,
{
    let BoundState {
        fragmentation,
        protocol_hooks,
        message_assembler,
        requested_frame_length,
        effective_budgets,
        message_assembly,
    } = state;
    InboundFrames {
        // A frame read while the previous one was still being handled, so the
        // loop never polls the read half twice for one inbound frame.
        pending: None,
        pending_since: None,
        pipeline: FramePipeline::with_hooks(fragmentation, protocol_hooks),
        message_assembly: message_assembler.map(|_| {
            frame_handling::new_message_assembly_state(
                fragmentation,
                requested_frame_length,
                Some(effective_budgets),
                message_assembly,
            )
        }),
        // Armed on the first silent read, so a fresh connection never starts by
        // purging state it has not buffered.
        read_deadline: None,
        evicted_streams: Vec::new(),
    }
}
