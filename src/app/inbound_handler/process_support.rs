//! Helpers that keep [`super::process_connection`] readable as steps.
//!
//! The connection entry point owns setup and teardown around the framed work.
//! These helpers split the borrowed context into the runtime configuration and
//! its hooks, race setup against the server drain, and turn a processing
//! result into the connection's exit status.

use log::warn;
use tokio::io;
use tracing::debug;

use super::{ConnectionProcessingContext, PublishedConnection};
use crate::{
    app::{
        ConnectionView,
        connection_runtime::InboundConfig,
        envelope::Packet,
        lifecycle::SetupHook,
    },
    close::{CloseControl, DrainSignal},
    codec::FrameCodec,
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
            max_concurrent_assemblies: self.max_concurrent_assemblies,
            read_timeout_ms: self.read_timeout_ms,
            shutdown: self.shutdown,
            drain: self.drain,
            published,
            origin: self.origin,
            recovery_hook: self.recovery_hook,
            recovery_config: self.recovery_config,
        }
    }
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
