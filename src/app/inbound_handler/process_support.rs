//! Helpers that keep [`super::process_connection`] readable as steps.
//!
//! The shared connection lifecycle owns setup and teardown around the framed
//! work. These helpers resolve the envelope driver's byte budgets and inbound
//! frame state, install the setup context observed on the pipeline, and turn a
//! processing result into the connection's reported exit status.

use log::warn;
use tokio::io;

use super::{
    core::StreamProcessingContext,
    frames::InboundFrames,
    inbound_frames::{BoundState, build_inbound_frames},
};
use crate::{
    app::{
        codec_driver::FramePipeline,
        envelope::Packet,
        frame_handling,
        memory_budgets::MemoryBudgets,
        message_assembly_config::MessageAssemblyConfig,
        recovery_codec::DecodedItem,
    },
    codec::FrameCodec,
    hooks::{ConnectionContext, ErasedProtocolError, ProtocolHooks},
    inactivity::{InactivityHandle, InactivityTimer},
    message_assembler::MessageAssembler,
    serializer::Serializer,
};

/// Resolve the byte budgets this connection enforces.
///
/// An explicit [`MemoryBudgets`] value is used as written. Otherwise the
/// budgets are derived from the codec's frame length, raised when an explicit
/// assembly cap would otherwise be contradicted by them.
///
/// The assembly cap only reaches the derivation when an assembler will use it:
/// without one the assembly configuration has no effect on the connection, so
/// it must not inflate budgets sized for a feature that is not installed.
pub(super) fn resolve_budgets(
    memory_budgets: Option<MemoryBudgets>,
    message_assembler: Option<&dyn MessageAssembler>,
    message_assembly: MessageAssemblyConfig,
    requested_frame_length: usize,
) -> MemoryBudgets {
    let assembly_size_cap = message_assembler.and_then(|_| message_assembly.max_message_size());
    frame_handling::resolve_effective_budgets(
        memory_budgets,
        requested_frame_length,
        assembly_size_cap,
    )
}

/// Resolve a connection's read budgets and build its inbound frame state.
///
/// The codec's frame length and the effective budgets feed both the frame
/// pipeline and the dispatch context, so resolving them together keeps the
/// two readers of those limits agreeing on one set of values.
pub(super) fn build_inbound<S, E, F>(
    connection: &StreamProcessingContext<'_, S, E, F>,
    protocol_hooks: ProtocolHooks<F::Frame, ErasedProtocolError>,
    connection_codec: &F,
) -> (
    MemoryBudgets,
    InboundFrames<DecodedItem<F::Frame>, F::Frame>,
)
where
    S: Serializer + Send + Sync,
    E: Packet,
    F: FrameCodec,
{
    let requested_frame_length = connection_codec.max_frame_length();
    let effective_budgets = resolve_budgets(
        connection.memory_budgets,
        connection.message_assembler,
        connection.message_assembly,
        requested_frame_length,
    );
    let inbound = build_inbound_frames::<F>(BoundState {
        fragmentation: connection.fragmentation,
        protocol_hooks,
        message_assembler: connection.message_assembler,
        requested_frame_length,
        effective_budgets,
        message_assembly: connection.message_assembly,
    });
    (effective_budgets, inbound)
}

/// Report a processing failure after teardown has run, then return it.
///
/// The result is consumed rather than propagated with `?`, because an early
/// return would skip finalization and leak per-connection resources.
pub(crate) fn report_outcome(result: io::Result<()>) -> io::Result<()> {
    match result {
        Ok(()) => Ok(()),
        Err(error) => {
            warn!(
                "connection terminated with error: correlation_id={:?}, error={error:?}",
                None::<u64>
            );
            Err(error)
        }
    }
}

/// Give the pipeline the context setup observed, and return its deadline timer.
///
/// Installing the value setup observed — rather than rebuilding an equal one —
/// means state setup leaves in the context carries into every later callback.
/// The sink-owned pipeline runs `before_send` too, so it must know which
/// connection the callback is running for. The timer is taken first because
/// the loop waits on the same deadline the context's handle writes.
pub(super) fn install_context<T>(
    pipeline: &mut FramePipeline<T>,
    context: ConnectionContext,
) -> Option<InactivityTimer> {
    let timer = context.inactivity().map(InactivityHandle::timer);
    pipeline.set_context(context);
    timer
}
