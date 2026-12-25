//! Connection-local runtime configuration and at-most-once finalization.
//!
//! A [`PreparedApp`](crate::app::PreparedApp) is immutable and shared by every
//! connection task. This module supplies the other half of that ownership
//! split: one [`InboundConfig`] per accepted connection holds borrowed
//! template inputs plus the published connection, and
//! [`process_stream_with_state`] drives the shared frame-processing loop with
//! the setup state lent to handlers.
//!
//! Finalization is a three-state machine rather than a `Drop` guard:
//!
//! - `NotSetUp` means no setup hook ran, so no teardown is owed;
//! - `Armed(C)` means setup produced state and teardown is owed exactly once;
//! - `Finalized` means the state has been taken and teardown must not run again.
//!
//! The driver takes the state and marks the finalizer `Finalized` *before*
//! invoking the asynchronous teardown callback. Consequently a teardown panic
//! cannot run teardown twice, and an error followed by outer task finalization
//! cannot repeat it either.
//!
//! # Ordering
//!
//! Setup completes before the connection codec is cloned or the maximum frame
//! buffer is reserved: a setup hook that is still pending cannot hold up to a
//! frame's worth of buffer per connection, and a custom codec is not
//! initialized before setup establishes its state.
//!
//! Inbound processing owns the framed stream. When processing stops, that
//! framing is dropped before teardown is awaited, which releases the transport
//! first. A teardown callback that waits for the peer to observe closure can
//! therefore make progress instead of deadlocking against a transport this
//! runtime still holds.
//!
//! # Accepted gaps
//!
//! The guarantee covers every terminal outcome that resumes execution inside
//! the connection task: clean end of stream, decode and protocol errors,
//! transport read and write errors, read-timeout-driven continuation (which
//! does not terminate the connection), cooperative cancellation, and a handler
//! panic recovered by this runtime. Handlers cannot return errors; a handler
//! failure means the handler panicked.
//!
//! The following terminal paths cannot safely await an async teardown and are
//! accepted, documented gaps:
//!
//! - the connection future is dropped, or its Tokio task is aborted, while processing or teardown
//!   is pending;
//! - setup panics, or never completes and is dropped by its caller;
//! - teardown itself panics, in which case it is not retried; and
//! - builds compiled with `panic = "abort"`, where no unwinding or cleanup point exists at all.
//!
//! A read timeout purges expired outbound and assembly state and continues
//! waiting; it is not a terminal outcome.

pub(crate) mod finalizer;

#[cfg(test)]
#[path = "finalizer_properties.rs"]
mod finalizer_properties;

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

#[cfg(test)]
#[path = "ordering_tests.rs"]
mod ordering_tests;

#[cfg(test)]
#[path = "diagnostics_tests.rs"]
mod diagnostics_tests;

#[cfg(test)]
#[path = "dispatch_tests.rs"]
mod dispatch_tests;

#[cfg(test)]
#[path = "recovery_peer_tests.rs"]
mod recovery_peer_tests;

#[cfg(test)]
#[path = "lending_tests.rs"]
mod lending_tests;

#[cfg(test)]
#[path = "publish_failure_tests.rs"]
mod publish_failure_tests;

#[cfg(test)]
#[path = "lifecycle_finish_tests.rs"]
mod lifecycle_finish_tests;

use std::{collections::HashMap, io};

use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::sync::CancellationToken;

use super::{
    ResponseHandler,
    StreamingHandler,
    connection_view::LentState,
    envelope::{Envelope, Packet},
    inbound_handler::{
        PublishedConnection,
        core::{StreamProcessingContext, process_stream},
    },
    memory_budgets::MemoryBudgets,
    message_assembly_config::MessageAssemblyConfig,
};
use crate::{
    close::DrainSignal,
    codec::{FrameCodec, RecoveryConfig, RecoveryPolicyHook},
    frame::FrameMetadata,
    hooks::{ConnectionOrigin, ErasedProtocolError, ProtocolHooks},
    inactivity::InactivityConfig,
    message::{DecodeWith, EncodeWith},
    message_assembler::MessageAssembler,
    middleware::HandlerService,
    serializer::Serializer,
};

/// Immutable configuration borrowed by one connection's processing future.
///
/// Every field is template-owned and shared across connections; none of it is
/// mutated while the connection runs.
pub(crate) struct InboundConfig<'a, S, E, F>
where
    S: Serializer + Send + Sync,
    E: Packet,
    F: FrameCodec,
{
    /// Immutable middleware chains used to dispatch decoded envelopes.
    pub(crate) routes: &'a HashMap<u32, HandlerService<E>>,
    /// Streaming handlers keyed by message identifier.
    pub(crate) streaming_routes: &'a HashMap<u32, StreamingHandler>,
    /// Optional handler consulted when a buffered message matches no route.
    pub(crate) fallback: Option<&'a ResponseHandler<E>>,
    /// Serializer shared by all frames on the connection.
    pub(crate) serializer: &'a S,
    /// Codec configuration shared by all frames on the connection.
    pub(crate) codec: &'a F,
    /// Optional assembly strategy for multi-frame protocol messages.
    pub(crate) message_assembler: Option<&'a dyn MessageAssembler>,
    /// Fragmentation settings used to initialize the frame pipeline.
    pub(crate) fragmentation: Option<crate::fragment::FragmentationConfig>,
    /// Protocol hooks built for this connection from the installed protocol.
    pub(crate) protocol_hooks: ProtocolHooks<F::Frame, ErasedProtocolError>,
    /// Optional byte budgets enforced while processing the connection.
    pub(crate) memory_budgets: Option<MemoryBudgets>,
    /// Explicit message-assembly limits; unset fields keep derived defaults.
    pub(crate) message_assembly: MessageAssemblyConfig,
    /// Maximum interval to wait for the next inbound frame.
    pub(crate) read_timeout_ms: u64,
    /// Optional inactivity deadline armed for every connection.
    pub(crate) inactivity: Option<InactivityConfig>,
    /// Per-connection shutdown signal; cancelling it stops this connection.
    pub(crate) shutdown: &'a CancellationToken,
    /// Server drain signal; requesting it closes this connection gracefully.
    pub(crate) drain: &'a DrainSignal,
    /// Push queues and registry entry claimed before setup ran.
    pub(crate) published: PublishedConnection<F::Frame>,
    /// Accept-side facts the server resolved before handing over the stream.
    pub(crate) origin: ConnectionOrigin,
    /// Optional hook consulted when a decoder fails on this connection.
    pub(crate) recovery_hook: Option<&'a dyn RecoveryPolicyHook>,
    /// Global recovery settings copied for this connection.
    pub(crate) recovery_config: RecoveryConfig,
}

/// Drive the shared frame-processing loop to completion.
///
/// Framing state, the response actor, and the frame pipeline are all locals of
/// the processing future. Dropping them before returning, or during an unwind,
/// releases the transport before the caller awaits teardown.
pub(crate) async fn process_stream_with_state<S, E, F, W>(
    stream: W,
    config: InboundConfig<'_, S, E, F>,
    state: Option<LentState<'_>>,
) -> io::Result<()>
where
    S: Serializer + FrameMetadata<Frame = Envelope> + Send + Sync + 'static,
    E: Packet,
    F: FrameCodec,
    W: AsyncRead + AsyncWrite + Send + Unpin,
    Envelope: DecodeWith<S> + EncodeWith<S>,
{
    let InboundConfig {
        routes,
        streaming_routes,
        fallback,
        serializer,
        codec,
        message_assembler,
        fragmentation,
        protocol_hooks,
        memory_budgets,
        message_assembly,
        read_timeout_ms,
        inactivity,
        shutdown,
        drain,
        published,
        origin,
        recovery_hook,
        recovery_config,
    } = config;
    process_stream(
        stream,
        published,
        StreamProcessingContext {
            routes,
            streaming_routes,
            fallback,
            serializer,
            codec,
            message_assembler,
            fragmentation,
            protocol_hooks,
            memory_budgets,
            message_assembly,
            recovery_hook,
            recovery_config,
            read_timeout_ms,
            inactivity,
            shutdown,
            drain,
            origin,
            state,
        },
    )
    .await
}
