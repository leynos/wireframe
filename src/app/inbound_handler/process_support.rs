//! Helpers that keep [`super::process_connection`] readable as steps.
//!
//! The connection entry point owns setup and teardown around the framed work.
//! These helpers split the borrowed context into the runtime configuration and
//! its hooks, race setup against the server drain, and turn a processing
//! result into the connection's exit status.

use log::warn;
use tokio::io;

use super::ConnectionProcessingContext;
use crate::{
    app::{
        connection_runtime::InboundConfig,
        envelope::Packet,
        frame_handling,
        lifecycle::ConnectionSetup,
        memory_budgets::MemoryBudgets,
        message_assembler::MessageAssembler,
        message_assembly_config::MessageAssemblyConfig,
    },
    close::DrainSignal,
    codec::FrameCodec,
    serializer::Serializer,
};

/// What setup produced before the connection's framed work began.
pub(super) enum SetupOutcome<C> {
    /// Setup finished, or the connection registered no hook.
    Ready(Option<C>),
    /// The server drain's deadline passed before setup finished.
    Drained,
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
    /// caller reads them before the rest of the context moves here.
    pub(super) fn into_inbound_config(self) -> InboundConfig<'a, S, E, F> {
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
            shutdown: self.shutdown,
            drain: self.drain,
            push_queues: self.push_queues,
            session_registry: self.session_registry,
            peer_addr: self.peer_addr,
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

/// Await the optional setup hook, unless the drain deadline passes first.
///
/// A drained setup produced no state, so the caller ends the connection
/// without teardown: there is nothing to release.
pub(super) async fn await_setup<C>(
    setup: Option<&ConnectionSetup<C>>,
    drain: &DrainSignal,
) -> SetupOutcome<C> {
    let Some(hook) = setup else {
        return SetupOutcome::Ready(None);
    };
    tokio::select! {
        biased;
        state = hook() => SetupOutcome::Ready(Some(state)),
        () = drain.expired() => SetupOutcome::Drained,
    }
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
