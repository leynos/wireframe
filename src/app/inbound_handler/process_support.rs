//! Helpers that keep [`super::process_connection`] readable as steps.
//!
//! The connection entry point owns setup and teardown around the framed work.
//! These helpers split the borrowed context into the runtime configuration and
//! its hooks, race setup against the server drain, install the setup context
//! observed on the pipeline, and turn a processing result into the connection's
//! exit status.

use log::warn;
use tokio::io;
use tracing::debug;

use super::{
    ConnectionProcessingContext,
    PublishedConnection,
    core::StreamProcessingContext,
    frames::InboundFrames,
    inbound_frames::{BoundState, build_inbound_frames},
};
use crate::{
    app::{
        ConnectionView,
        codec_driver::FramePipeline,
        connection_runtime::InboundConfig,
        envelope::Packet,
        frame_handling,
        lifecycle::SetupHook,
        memory_budgets::MemoryBudgets,
        message_assembly_config::MessageAssemblyConfig,
        recovery_codec::DecodedItem,
    },
    close::{CloseControl, DrainSignal},
    codec::FrameCodec,
    hooks::{ConnectionContext, ErasedProtocolError, ProtocolHooks},
    inactivity::{InactivityHandle, InactivityTimer},
    message_assembler::MessageAssembler,
    metrics::close::{ClosePreemptionCause, inc_close_preemption},
    serializer::Serializer,
    session::ConnectionId,
};

/// What setup produced before the connection's framed work began.
pub(super) enum SetupOutcome<C> {
    /// Setup finished, or the connection registered no hook.
    Ready(Option<C>),
    /// The server drain's deadline passed before setup finished.
    Drained,
    /// A close of this connection preempted setup before it finished.
    Closed,
}

/// What can end a connection while its setup hook is still running.
///
/// Grouped because both are watched for the whole of setup and neither is
/// part of the runtime's configuration.
pub(super) struct SetupStops<'a> {
    /// Server drain; its deadline ends a setup that has not finished.
    pub(super) drain: &'a DrainSignal,
    /// This connection's close control, reachable through its published
    /// push handle from before setup starts.
    pub(super) close: &'a CloseControl,
}

impl<'a, S, C, E, F> ConnectionProcessingContext<'a, S, C, E, F>
where
    S: Serializer + Send + Sync,
    C: Send + 'static,
    E: Packet,
    F: FrameCodec,
{
    /// Split the borrowed inputs into the runtime's configuration.
    ///
    /// The setup and teardown hooks are not part of the configuration, so the
    /// caller reads them before the rest of the context moves here. The
    /// queue template and registry are consumed too: `published` is what the
    /// caller built from them before setup ran.
    pub(super) fn into_inbound_config(
        self,
        published: PublishedConnection<F::Frame>,
    ) -> InboundConfig<'a, S, E, F> {
        InboundConfig {
            routes: self.routes,
            streaming_routes: self.streaming_routes,
            fallback: self.fallback,
            serializer: self.serializer,
            codec: self.codec,
            message_assembler: self.message_assembler,
            fragmentation: self.fragmentation,
            protocol_hooks: self.protocol_hooks,
            memory_budgets: self.memory_budgets,
            message_assembly: self.message_assembly,
            read_timeout_ms: self.read_timeout_ms,
            inactivity: self.inactivity,
            shutdown: self.shutdown,
            drain: self.drain,
            published,
            origin: self.origin,
            recovery_hook: self.recovery_hook,
            recovery_config: self.recovery_config,
        }
    }
}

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

/// Await the optional setup hook, unless a drain or a close ends it first.
///
/// The connection is published before setup runs, so a caller can ask it to
/// close while setup is pending. An immediate close, or a graceful close whose
/// deadline has passed, preempts setup exactly as it preempts the frame loop;
/// nothing else would act on the request until setup returned.
///
/// A setup that did not finish produced no state, so the caller ends the
/// connection without teardown: there is nothing to release.
pub(super) async fn await_setup<C>(
    setup: Option<&SetupHook<C>>,
    identity: ConnectionView<'static>,
    stops: SetupStops<'_>,
) -> SetupOutcome<C> {
    let Some(hook) = setup else {
        return SetupOutcome::Ready(None);
    };
    tokio::select! {
        biased;
        state = hook.run(identity) => SetupOutcome::Ready(Some(state)),
        () = stops.drain.expired() => SetupOutcome::Drained,
        () = stops.close.preempted() => SetupOutcome::Closed,
    }
}

/// Report a close or drain that ended setup before it produced state.
///
/// The connection is published before setup runs, so a caller can end it
/// while the callback is still pending. That is a new way for a connection to
/// stop without ever entering the framed loop, and the stage is named in the
/// log because an operator otherwise cannot tell it from a loop preemption.
/// The counter is the same one the frame loop increments, so a dashboard sees
/// every close that had to preempt work.
pub(super) fn report_setup_preemption(
    connection_id: Option<ConnectionId>,
    cause: ClosePreemptionCause,
) {
    inc_close_preemption(cause);
    debug!(
        stage = "setup",
        cause = cause.as_str(),
        connection_id = ?connection_id,
        "connection setup preempted before it produced state"
    );
}

/// Report a processing failure after teardown has run, then return it.
///
/// The result is consumed rather than propagated with `?`, because an early
/// return would skip finalization and leak per-connection resources.
pub(super) fn report_outcome(result: io::Result<()>) -> io::Result<()> {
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
