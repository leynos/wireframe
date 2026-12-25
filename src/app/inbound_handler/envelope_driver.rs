//! Envelope-path driver for the shared connection lifecycle.
//!
//! The envelope runtime is the first implementation of the protocol-neutral
//! [`ConnectionDriver`]: it builds an [`InboundConfig`] once the lifecycle has
//! published the connection, then delegates to
//! [`process_stream_with_state`]. Keeping the configuration in this driver
//! lets `process_connection` share publication, setup, finalization and panic
//! recovery with the native adapter path.

use std::{collections::HashMap, marker::PhantomData, pin::Pin};

use futures::Future;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::sync::CancellationToken;

use crate::{
    adapter::AbandonCause,
    app::{
        ResponseHandler,
        StreamingHandler,
        connection_lifecycle::{ConnectionDriver, ProcessInput},
        connection_runtime::{InboundConfig, process_stream_with_state},
        envelope::{Envelope, Packet},
        memory_budgets::MemoryBudgets,
        message_assembly_config::MessageAssemblyConfig,
    },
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

/// Per-connection envelope configuration owned by the driver.
pub(super) struct EnvelopeDriver<'a, S, C, E, F>
where
    S: Serializer + Send + Sync,
    E: Packet,
    F: FrameCodec,
{
    /// Immutable middleware chains used to dispatch decoded envelopes.
    pub(super) routes: &'a HashMap<u32, HandlerService<E>>,
    /// Streaming handlers keyed by message identifier.
    pub(super) streaming_routes: &'a HashMap<u32, StreamingHandler>,
    /// Optional handler consulted when a buffered message matches no route.
    pub(super) fallback: Option<&'a ResponseHandler<E>>,
    /// Serializer shared by all frames on the connection.
    pub(super) serializer: &'a S,
    /// Codec configuration shared by all frames on the connection.
    pub(super) codec: &'a F,
    /// Optional assembly strategy for multi-frame protocol messages.
    pub(super) message_assembler: Option<&'a dyn MessageAssembler>,
    /// Fragmentation settings used to initialize the frame pipeline.
    pub(super) fragmentation: Option<crate::fragment::FragmentationConfig>,
    /// Protocol hooks built for this connection from the installed protocol.
    pub(super) protocol_hooks: ProtocolHooks<F::Frame, ErasedProtocolError>,
    /// Optional byte budgets enforced while processing the connection.
    pub(super) memory_budgets: Option<MemoryBudgets>,
    /// Explicit message-assembly limits; unset fields keep derived defaults.
    pub(super) message_assembly: MessageAssemblyConfig,
    /// Maximum interval to wait for the next inbound frame.
    pub(super) read_timeout_ms: u64,
    /// Optional inactivity deadline armed for every connection.
    pub(super) inactivity: Option<InactivityConfig>,
    /// Server shutdown signal; cancelling it stops this connection.
    pub(super) shutdown: &'a CancellationToken,
    /// Server drain signal; requesting it closes this connection gracefully.
    pub(super) drain: &'a DrainSignal,
    /// Accept-side facts the server resolved before handing over the stream.
    pub(super) origin: ConnectionOrigin,
    /// Optional hook consulted when a decoder fails on this connection.
    pub(super) recovery_hook: Option<&'a dyn RecoveryPolicyHook>,
    /// Global recovery settings copied for this connection.
    pub(super) recovery_config: RecoveryConfig,
    /// Connection-state marker kept for the driver's generic parameter.
    pub(super) _state: PhantomData<C>,
}

impl<C, S, E, F, W> ConnectionDriver<C, F::Frame, W> for EnvelopeDriver<'_, S, C, E, F>
where
    C: Send + 'static,
    S: Serializer + FrameMetadata<Frame = Envelope> + Send + Sync + 'static,
    E: Packet,
    F: FrameCodec,
    W: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    Envelope: DecodeWith<S> + EncodeWith<S>,
{
    fn process<'a>(
        &'a mut self,
        input: ProcessInput<'a, W, F::Frame>,
    ) -> Pin<Box<dyn Future<Output = std::io::Result<()>> + Send + 'a>> {
        let ProcessInput {
            stream,
            published,
            state,
            ..
        } = input;
        let config = InboundConfig {
            routes: self.routes,
            streaming_routes: self.streaming_routes,
            fallback: self.fallback,
            serializer: self.serializer,
            codec: self.codec,
            message_assembler: self.message_assembler,
            fragmentation: self.fragmentation,
            protocol_hooks: std::mem::take(&mut self.protocol_hooks),
            memory_budgets: self.memory_budgets,
            message_assembly: self.message_assembly,
            read_timeout_ms: self.read_timeout_ms,
            inactivity: self.inactivity,
            shutdown: self.shutdown,
            drain: self.drain,
            published,
            origin: self.origin.clone(),
            recovery_hook: self.recovery_hook,
            recovery_config: self.recovery_config.clone(),
        };
        Box::pin(process_stream_with_state::<S, E, F, W>(
            stream, config, state,
        ))
    }

    fn finish(&mut self, _cause: AbandonCause) {}
}
