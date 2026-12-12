//! Core wireframe client builder type.

use std::sync::Arc;

use crate::{
    client::{
        ClientCodecConfig,
        SocketOptions,
        assembly::EnvelopeOps,
        connect_parts::ClientBuildParts,
        hooks::{LifecycleHooks, RequestHooks},
        preamble_exchange::PreambleConfig,
        tracing_config::TracingConfig,
    },
    fragment::FragmentationConfig,
    message_assembler::MessageAssembler,
    serializer::BincodeSerializer,
};

/// Builder for [`WireframeClient`](crate::client::WireframeClient).
///
/// The builder supports four generic type parameters:
/// - `S`: The serializer type (default: `BincodeSerializer`)
/// - `P`: The preamble type (default: `()`)
/// - `C`: The connection state type returned by the setup hook (default: `()`)
/// - `F`: The frame codec (default: [`ClientCodecConfig`], a length prefix)
///
/// # Examples
///
/// ```
/// use wireframe::client::WireframeClientBuilder;
///
/// let builder = WireframeClientBuilder::new();
/// let _ = builder;
/// ```
pub struct WireframeClientBuilder<S = BincodeSerializer, P = (), C = (), F = ClientCodecConfig> {
    /// Serializer retained until a physical connection is created.
    pub(crate) serializer: S,
    /// Frame codec whose halves frame each connection.
    pub(crate) codec: F,
    /// OS-level options applied before opening the TCP stream.
    pub(crate) socket_options: SocketOptions,
    /// Optional handshake recipe, including callbacks and timeout.
    pub(crate) preamble_config: Option<PreambleConfig<P>>,
    /// Setup and teardown callbacks that own per-connection state.
    pub(crate) lifecycle_hooks: LifecycleHooks<C>,
    /// Hooks invoked around request dispatch on each connection.
    pub(crate) request_hooks: RequestHooks<C>,
    /// Span levels and timing switches copied into each connection.
    pub(crate) tracing_config: TracingConfig,
    /// Optional transport fragmentation settings for each connection.
    pub(crate) fragmentation: Option<FragmentationConfig>,
    /// Optional protocol assembler shared by each connection.
    pub(crate) message_assembler: Option<Arc<dyn MessageAssembler>>,
    /// Serializer-bound envelope operations required by either layer.
    pub(crate) envelope_ops: Option<EnvelopeOps<S>>,
}

impl WireframeClientBuilder<BincodeSerializer, (), ()> {
    /// Create a new builder with default settings.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::client::WireframeClientBuilder;
    ///
    /// let builder = WireframeClientBuilder::new();
    /// let _ = builder;
    /// ```
    #[must_use]
    pub fn new() -> Self {
        Self {
            serializer: BincodeSerializer,
            codec: ClientCodecConfig::default(),
            socket_options: SocketOptions::default(),
            preamble_config: None,
            lifecycle_hooks: LifecycleHooks::default(),
            request_hooks: RequestHooks::default(),
            tracing_config: TracingConfig::default(),
            fragmentation: None,
            message_assembler: None,
            envelope_ops: None,
        }
    }
}

impl Default for WireframeClientBuilder<BincodeSerializer, (), ()> {
    fn default() -> Self { Self::new() }
}

impl<S, P, C, F> WireframeClientBuilder<S, P, C, F> {
    /// Consume the builder into the shared physical-connection recipe.
    pub(crate) fn into_parts(self) -> ClientBuildParts<S, P, C, F> {
        ClientBuildParts {
            serializer: self.serializer,
            codec: self.codec,
            socket_options: self.socket_options,
            preamble_config: self.preamble_config,
            lifecycle_hooks: self.lifecycle_hooks,
            request_hooks: self.request_hooks,
            tracing_config: self.tracing_config,
            fragmentation: self.fragmentation,
            message_assembler: self.message_assembler,
            envelope_ops: self.envelope_ops,
        }
    }
}
