//! Shared frame and stream processing for prepared application routes.
//!
//! [`process_stream`] prepares the framed transport, assembly state, push
//! queues, and response actor, then hands the reader, sink, and actor to
//! [`stream_dispatch::run`]. [`decode_and_assemble`] turns a raw frame into a
//! [`FrameOutcome`] by decoding its envelope, reassembling fragments, and
//! applying protocol-level assembly.
//!
//! The streaming loop reaches this module through
//! [`stream_frame::dispatch_frame`](super::stream_frame::dispatch_frame), which
//! calls [`decode_and_assemble`] for every inbound frame.
//!
//! Push queues and the stop token arrive through [`StreamProcessingContext`]:
//! the queue template, the connection's child shutdown token, the
//! [`SessionRegistry`](crate::session::SessionRegistry), and the peer address.

use std::{collections::HashMap, net::SocketAddr, num::NonZeroUsize, sync::Arc, time::Duration};

use tokio::io::{self, AsyncRead, AsyncWrite};
use tokio_util::sync::CancellationToken;

use super::{
    super::{
        ResponseHandler,
        StreamingHandler,
        codec_driver::FramePipeline,
        envelope::{Envelope, Packet},
        frame_handling::{self, FrameOutcome},
        memory_budgets::MemoryBudgets,
    },
    MAX_DESER_FAILURES,
    actor::{
        CancellationGuard,
        ConnectionActorInit,
        ConnectionResponseActor,
        build_connection_actor,
    },
    connection_close::run_until_preempted_with,
    dispatch::parse_envelope,
    framing::{prepare_connection_framing, report_truncation},
    inbound_frames::{BoundState, build_inbound_frames},
    preemption::DiscardReporting,
    recovery,
    stream_dispatch::{self, DispatchContext},
};
use crate::{
    close::DrainSignal,
    codec::{FrameCodec, RecoveryConfig, RecoveryPolicyHook},
    frame::FrameMetadata,
    hooks::{ConnectionContext, ErasedProtocolError, ProtocolHooks},
    inactivity::{ActivityEvent, InactivityConfig, InactivityHandle, InactivityTimer},
    message::{DecodeWith, EncodeWith},
    message_assembler::{MessageAssembler, MessageAssemblyState},
    middleware::HandlerService,
    push::PushQueuesBuilder,
    serializer::Serializer,
    session::SessionRegistry,
};
#[cfg(test)]
#[path = "core_tests.rs"]
mod tests;

/// Immutable stream-wide configuration shared by all inbound frames.
pub(crate) struct StreamProcessingContext<'a, S, E, F>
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
    /// Protocol hooks applied to every outbound frame on this connection.
    pub(crate) protocol_hooks: ProtocolHooks<F::Frame, ErasedProtocolError>,
    /// Optional byte budgets enforced while processing the connection.
    pub(crate) memory_budgets: Option<MemoryBudgets>,
    /// Optional cap on concurrently in-flight message assemblies.
    pub(crate) max_concurrent_assemblies: Option<NonZeroUsize>,
    /// Optional hook consulted when a decoder fails on this connection.
    pub(crate) recovery_hook: Option<&'a dyn RecoveryPolicyHook>,
    /// Global recovery settings copied for this connection.
    pub(crate) recovery_config: RecoveryConfig,
    /// Maximum interval to wait for the next inbound frame.
    pub(crate) read_timeout_ms: u64,
    /// Optional inactivity deadline armed for every connection.
    pub(crate) inactivity: Option<InactivityConfig>,
    /// Server shutdown signal; cancelling it stops this connection.
    pub(crate) shutdown: &'a CancellationToken,
    /// Server drain signal; requesting it closes this connection gracefully.
    pub(crate) drain: &'a DrainSignal,
    /// Template cloned to build this connection's push queues.
    pub(crate) push_queues: PushQueuesBuilder<F::Frame>,
    /// Registry this connection publishes its push handle to.
    pub(crate) session_registry: Arc<SessionRegistry<F::Frame>>,
    /// Peer address of the accepted socket, when the server reported one.
    pub(crate) peer_addr: Option<SocketAddr>,
}

/// Inputs the response actor is built from, other than its protocol hooks.
struct ActorSetup<'a, F>
where
    F: FrameCodec,
{
    /// Connection-local stop token the actor observes.
    shutdown: CancellationToken,
    /// Registry the connection publishes its push handle to.
    registry: &'a Arc<SessionRegistry<F::Frame>>,
    /// Template cloned to build this connection's push queues.
    push_queues: &'a PushQueuesBuilder<F::Frame>,
    /// Peer address of the accepted socket, when the server reported one.
    peer_addr: Option<SocketAddr>,
    /// Inactivity deadline to arm for the connection, when one is configured.
    inactivity: Option<InactivityConfig>,
}

/// Build the response actor and report the context setup observed.
///
/// The hooks are borrowed rather than cloned, so setup dispatches through the
/// one strong protocol reference they already hold; the caller moves the same
/// value into the connection's pipeline. The cancellation guard is returned
/// too: it cancels the connection's shutdown token when dropped, so it must
/// live for as long as the connection does.
fn build_actor<F>(
    protocol_hooks: &mut ProtocolHooks<F::Frame, ErasedProtocolError>,
    setup: ActorSetup<'_, F>,
) -> io::Result<(
    ConnectionResponseActor<F>,
    CancellationGuard,
    ConnectionContext,
)>
where
    F: FrameCodec,
{
    let ActorSetup {
        shutdown,
        registry,
        push_queues,
        peer_addr,
        inactivity,
    } = setup;
    build_connection_actor::<F>(ConnectionActorInit {
        protocol_hooks,
        shutdown,
        registry,
        push_queues,
        // The deadline is armed before setup runs, so the period covers the
        // whole connection and the setup callback can already re-arm it or
        // keep the handle.
        context: ConnectionContext::default()
            .with_peer_addr(peer_addr)
            .with_inactivity(inactivity.map(InactivityHandle::armed)),
    })
}

/// Give the pipeline the context setup observed, and return its deadline timer.
///
/// Installing the value setup observed — rather than rebuilding an equal one —
/// means state setup leaves in the context carries into every later callback.
/// The sink-owned pipeline runs `before_send` too, so it must know which
/// connection the callback is running for. The timer is taken first because
/// the loop waits on the same deadline the context's handle writes.
fn install_context<T>(
    pipeline: &mut FramePipeline<T>,
    context: ConnectionContext,
) -> Option<InactivityTimer> {
    let timer = context.inactivity().map(InactivityHandle::timer);
    pipeline.set_context(context);
    timer
}

/// Read and process frames until the stream closes or an I/O error occurs.
pub(crate) async fn process_stream<S, E, F, W>(
    stream: W,
    connection: StreamProcessingContext<'_, S, E, F>,
) -> io::Result<()>
where
    S: Serializer + FrameMetadata<Frame = Envelope> + Send + Sync + 'static,
    E: Packet,
    F: FrameCodec,
    W: AsyncRead + AsyncWrite + Send + Unpin,
    Envelope: DecodeWith<S> + EncodeWith<S>,
{
    let mut connection = context;
    // A child token so the guard below cancels only this connection, while a
    // server shutdown still reaches it through the parent.
    let connection_shutdown = connection.shutdown.child_token();
    // Cancelled only by a clean EOF, which is permanent for the connection.
    let peer_eof = CancellationToken::new();
    // Protocol setup borrows the hooks value that will own this connection's
    // single protocol reference, then that same value moves into the pipeline
    // below. Cloning the protocol for setup would give the connection a second
    // strong reference while setup is pending, so the value is taken out of
    // the context and a default left in its place.
    let mut protocol_hooks = std::mem::take(&mut connection.protocol_hooks);
    let (mut response_actor, _cancel_on_exit, connection_context) = build_actor::<F>(
        &mut protocol_hooks,
        ActorSetup {
            // A child token so the guard cancels only this connection, while
            // a server shutdown still reaches it through the parent.
            shutdown: connection.shutdown.child_token(),
            registry: &connection.session_registry,
            push_queues: &connection.push_queues,
            peer_addr: connection.peer_addr,
            inactivity: connection.inactivity,
        },
    )?;
    // The transport is declared after the actor bundle, so every exit path —
    // a return, an unwind, and a dropped connection future alike — releases
    // it before the bundle's guard publishes the close. A caller woken by
    // that close therefore finds the socket already closed.
    let (mut sink, mut reader, connection_codec) =
        prepare_connection_framing(stream, connection.codec).split();
    let requested_frame_length = connection_codec.max_frame_length();
    let effective_budgets = frame_handling::resolve_effective_budgets(
        connection.memory_budgets,
        requested_frame_length,
    );
    let mut inbound = build_inbound_frames::<F>(BoundState {
        fragmentation: connection.fragmentation,
        protocol_hooks,
        message_assembler: connection.message_assembler,
        requested_frame_length,
        effective_budgets,
        max_concurrent_assemblies: connection.max_concurrent_assemblies,
    });
    let inactivity = install_context(&mut inbound.pipeline, connection_context);
    let dispatch = dispatch_context(&connection, &connection_codec, effective_budgets);
    let recovery =
        recovery::RecoveryCoordinator::new(connection.recovery_hook, connection.recovery_config)
            .with_peer_address(connection.peer_addr);
    let close = response_actor.close_control();
    let discards = DiscardReporting::from_actor::<F>(&response_actor.actor);
    let run = stream_dispatch::run(stream_dispatch::Connection {
        reader: &mut reader,
        sink: &mut sink,
        inbound: &mut inbound,
        actor: &mut response_actor.actor,
        ctx: &dispatch,
        shutdown: connection.shutdown,
        peer_eof: &peer_eof,
        close: &close,
        recovery,
        wait: Duration::from_millis(connection.read_timeout_ms),
        inactivity,
    });
    // An immediate close, or a deadline that has passed, drops the loop here.
    let outcome = run_until_preempted_with(run, &close, connection.drain, discards).await;
    if let Err(error) = &outcome {
        // The reader still holds what the peer abandoned; report it first.
        report_truncation::<W, F>(&reader, &mut inbound.pipeline, error);
    }
    outcome
}

/// Borrow the stream-wide inputs one dispatch context needs.
///
/// The dispatch context holds only references and copied budgets, so it is
/// built from the connection's borrowed inputs rather than owned state.
fn dispatch_context<'a, S, E, F>(
    connection: &StreamProcessingContext<'a, S, E, F>,
    codec: &'a F,
    effective_budgets: MemoryBudgets,
) -> DispatchContext<'a, S, E, F>
where
    S: Serializer + Send + Sync,
    E: Packet,
    F: FrameCodec,
{
    DispatchContext {
        routes: connection.routes,
        streaming_routes: connection.streaming_routes,
        fallback: connection.fallback,
        serializer: connection.serializer,
        codec,
        message_assembler: connection.message_assembler,
        effective_budgets,
        read_timeout_ms: connection.read_timeout_ms,
    }
}

/// Borrowed inputs for turning one raw frame into a dispatch outcome.
pub(super) struct FrameBuildContext<'a, S, F>
where
    S: Serializer + Send + Sync,
    F: FrameCodec,
{
    /// Raw frame borrowed while decoding its envelope metadata and payload.
    pub(super) frame: &'a F::Frame,
    /// Serializer used to decode the envelope.
    pub(super) serializer: &'a S,
    /// Optional assembly strategy for multi-frame protocol messages.
    pub(super) message_assembler: Option<&'a dyn MessageAssembler>,
    /// Streaming route identifiers eligible for incremental delivery.
    pub(super) streaming_routes: &'a HashMap<u32, StreamingHandler>,
    /// Whether a streaming body already owns the dispatch slot.
    pub(super) stream_live: bool,
    /// Pipeline needed to reassemble fragmented input and emit responses.
    pub(super) pipeline: &'a mut FramePipeline<F::Frame>,
    /// Mutable assembly state retained across inbound frames.
    pub(super) message_assembly: &'a mut Option<MessageAssemblyState>,
    /// Failure counter used to enforce the malformed-input limit.
    pub(super) deser_failures: &'a mut u32,
}

/// Decode, reassemble, and assemble one inbound frame.
///
/// A frame that completes a logical message resets the consecutive-failure
/// counter; a frame that merely validates does not. See
/// [`clear_deser_failures_after`] for why each outcome is classified that way.
pub(super) fn decode_and_assemble<S, F>(
    context: FrameBuildContext<'_, S, F>,
) -> io::Result<FrameOutcome>
where
    S: Serializer + FrameMetadata<Frame = Envelope> + Send + Sync,
    F: FrameCodec,
    Envelope: DecodeWith<S>,
{
    let FrameBuildContext {
        frame,
        serializer,
        message_assembler,
        streaming_routes,
        stream_live,
        pipeline,
        message_assembly,
        deser_failures,
    } = context;
    let mut failure_tracker =
        frame_handling::DeserFailureTracker::new(deser_failures, MAX_DESER_FAILURES);
    let Some(envelope) = frame_handling::decode_envelope::<F>(
        parse_envelope(serializer, F::frame_payload(frame)),
        frame,
        &mut failure_tracker,
    )?
    else {
        return Ok(FrameOutcome::Pending);
    };
    let Some(reassembled_envelope) = frame_handling::reassemble_if_needed(
        pipeline,
        deser_failures,
        envelope,
        MAX_DESER_FAILURES,
    )?
    else {
        return Ok(FrameOutcome::Pending);
    };
    let outcome = frame_handling::assemble_if_needed(
        frame_handling::AssemblyRuntime::new(
            message_assembler,
            message_assembly,
            streaming_routes,
            stream_live,
        ),
        deser_failures,
        reassembled_envelope,
        MAX_DESER_FAILURES,
    )?;

    clear_deser_failures_after(&outcome, deser_failures);
    if completes_message(&outcome) {
        pipeline.record_activity(ActivityEvent::MessageCompleted);
    }
    Ok(outcome)
}

/// Clear the consecutive-failure counter after a frame that completed a message.
///
/// Only a completed message proves the peer is making progress, so only that
/// kind of frame ends the current failure run:
///
/// - a buffered message, or a streaming-route message assembled into a pre-filled fallback, arrived
///   in full;
/// - a streaming first frame or continuation that is also the last frame completes its message;
/// - a non-final streaming frame or a discarded continuation validated, but established no
///   completion;
/// - a [`FrameOutcome::Pending`] frame may be an accepted partial or a rejected frame, and a
///   [`FrameOutcome::StreamFailed`] rejection was counted before its outcome was built.
///
/// A peer that follows each rejected message with a fresh non-final first frame
/// would otherwise reset the count every time and never reach
/// [`MAX_DESER_FAILURES`] while completing no valid message.
const fn clear_deser_failures_after(outcome: &FrameOutcome, deser_failures: &mut u32) {
    if completes_message(outcome) {
        *deser_failures = 0;
    }
}

/// Return whether the outcome finished a logical message.
const fn completes_message(outcome: &FrameOutcome) -> bool {
    match outcome {
        FrameOutcome::Buffered(_) | FrameOutcome::StreamFallback { .. } => true,
        FrameOutcome::StreamStarted { is_last, .. } | FrameOutcome::StreamChunk { is_last, .. } => {
            *is_last
        }
        FrameOutcome::Pending | FrameOutcome::Discarded | FrameOutcome::StreamFailed { .. } => {
            false
        }
    }
}
