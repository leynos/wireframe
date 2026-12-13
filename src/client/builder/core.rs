//! Core wireframe client builder type.
//!
//! [`WireframeClientBuilder`] carries five type parameters: the serializer,
//! the preamble, the connection state, the frame codec, and the stream type.
//! Only the stream type `T` is new in this design; it defaults to
//! [`TcpStream`] so existing `connect(addr)` builders and callback annotations
//! keep their meaning, and `for_stream` retypes it for a caller-supplied
//! transport.

use std::{sync::Arc, time::Duration};

use tokio::net::TcpStream;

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
    preamble::DEFAULT_PREAMBLE_TIMEOUT,
    serializer::BincodeSerializer,
};

/// Builder for [`WireframeClient`](crate::client::WireframeClient).
///
/// The builder supports five generic type parameters:
/// - `S`: The serializer type (default: `BincodeSerializer`)
/// - `P`: The preamble type (default: `()`)
/// - `C`: The connection state type returned by the setup hook (default: `()`)
/// - `F`: The frame codec (default: [`ClientCodecConfig`], a length prefix)
/// - `T`: The stream type the preamble callbacks read from (default: [`TcpStream`]). Call
///   [`for_stream`](WireframeClientBuilder::for_stream) before registering callbacks to run the
///   client over a caller-supplied transport instead.
///
/// # Examples
///
/// ```
/// use wireframe::client::WireframeClientBuilder;
///
/// let builder = WireframeClientBuilder::new();
/// let _ = builder;
/// ```
pub struct WireframeClientBuilder<
    S = BincodeSerializer,
    P = (),
    C = (),
    F = ClientCodecConfig,
    T = TcpStream,
> {
    /// Serializer retained until a physical connection is created.
    pub(crate) serializer: S,
    /// Frame codec whose halves frame each connection.
    pub(crate) codec: F,
    /// OS-level options applied before opening the TCP stream.
    pub(crate) socket_options: SocketOptions,
    /// Optional handshake recipe, including its reply and failure callbacks.
    pub(crate) preamble_config: Option<PreambleConfig<P, T>>,
    /// Deadline for the preamble write and reply handler, independent of
    /// whether a preamble is configured yet.
    pub(crate) preamble_timeout: Option<Duration>,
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
            preamble_timeout: Some(DEFAULT_PREAMBLE_TIMEOUT),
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

impl<S, P, C, F, T> WireframeClientBuilder<S, P, C, F, T> {
    /// Consume the builder into the shared physical-connection recipe.
    pub(crate) fn into_parts(self) -> ClientBuildParts<S, P, C, F, T> {
        ClientBuildParts {
            serializer: self.serializer,
            codec: self.codec,
            socket_options: self.socket_options,
            preamble_config: self.preamble_config,
            preamble_timeout: self.preamble_timeout,
            lifecycle_hooks: self.lifecycle_hooks,
            request_hooks: self.request_hooks,
            tracing_config: self.tracing_config,
            fragmentation: self.fragmentation,
            message_assembler: self.message_assembler,
            envelope_ops: self.envelope_ops,
        }
    }
}
