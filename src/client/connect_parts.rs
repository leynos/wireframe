//! Shared connection construction parts for single and pooled clients.
//!
//! This module centralizes socket setup, preamble exchange, codec
//! configuration, and lifecycle hook execution so single-connection clients
//! and pooled connections share the exact same physical-connection semantics.

use std::{
    net::SocketAddr,
    sync::{Arc, atomic::AtomicU64},
    time::Duration,
};

use bincode::Encode;
use tokio::net::{TcpSocket, TcpStream};
use tokio_util::codec::Framed;

use super::{
    ClientCodecConfig,
    ClientError,
    ClientStream,
    WireframeClient,
    assembly::{ClientAssembly, EnvelopeOps},
    hooks::{LifecycleHooks, RequestHooks},
    preamble_exchange::{PreambleConfig, perform_preamble_exchange},
    runtime::client_framing,
    tracing_config::TracingConfig,
};
use crate::{
    codec::FrameCodec,
    fragment::FragmentationConfig,
    message_assembler::MessageAssembler,
    rewind_stream::RewindStream,
    serializer::Serializer,
};

/// Initial read-buffer hint bounded by the configured maximum frame length.
// Equivalent mutant: the value only sizes a `reserve` hint on the private
// `Framed` read buffer. No client API exposes that capacity, and it neither
// sets nor enforces frame limits (the codec's own halves do that) nor changes which
// frames are decoded, so no behavioural test can distinguish the mutants.
#[cfg_attr(test, mutants::skip)]
const fn initial_read_buffer_capacity() -> usize { 64 * 1024 }

/// Cloneable connection recipe used by pooled reconnect paths.
pub(crate) struct ClientBuildParts<S, P, C, F = ClientCodecConfig, T = TcpStream> {
    /// Serializer cloned into each reconnect attempt.
    pub(crate) serializer: S,
    /// Frame codec shared by pooled and direct clients.
    pub(crate) codec: F,
    /// Socket options applied before each TCP connection.
    pub(crate) socket_options: super::SocketOptions,
    /// Optional preamble exchange performed before framing starts.
    pub(crate) preamble_config: Option<PreambleConfig<P, T>>,
    /// Deadline for the preamble write and reply handler, applied only when a
    /// preamble is configured.
    pub(crate) preamble_timeout: Option<Duration>,
    /// Connection setup and teardown callbacks with their state type.
    pub(crate) lifecycle_hooks: LifecycleHooks<C>,
    /// Request-level callbacks copied into the resulting client.
    pub(crate) request_hooks: RequestHooks<C>,
    /// Span and timing configuration copied into the resulting client.
    pub(crate) tracing_config: TracingConfig,
    /// Optional transport fragmentation settings for each connection.
    pub(crate) fragmentation: Option<FragmentationConfig>,
    /// Optional protocol assembler shared by each connection.
    pub(crate) message_assembler: Option<Arc<dyn MessageAssembler>>,
    /// Serializer-bound envelope operations required by either layer.
    pub(crate) envelope_ops: Option<EnvelopeOps<S>>,
}

impl<S, P, C, F, T> Clone for ClientBuildParts<S, P, C, F, T>
where
    S: Clone,
    P: Clone,
    F: Clone,
{
    fn clone(&self) -> Self {
        Self {
            serializer: self.serializer.clone(),
            codec: self.codec.clone(),
            socket_options: self.socket_options,
            preamble_config: self.preamble_config.clone(),
            preamble_timeout: self.preamble_timeout,
            lifecycle_hooks: self.lifecycle_hooks.clone(),
            request_hooks: self.request_hooks.clone(),
            tracing_config: self.tracing_config.clone(),
            fragmentation: self.fragmentation,
            message_assembler: self.message_assembler.clone(),
            envelope_ops: self.envelope_ops,
        }
    }
}

impl<S, P, C, F> ClientBuildParts<S, P, C, F, TcpStream> {
    /// Establish one physical client connection from the captured recipe.
    pub(crate) async fn connect(
        self,
        addr: SocketAddr,
    ) -> Result<WireframeClient<S, RewindStream<TcpStream>, C, F>, ClientError>
    where
        S: Serializer + Send + Sync,
        P: Encode + Send + Sync + 'static,
        C: Send + 'static,
        F: FrameCodec,
    {
        let socket_options = self.socket_options;
        let stream = open_tcp_stream(addr, &socket_options);
        self.establish_stream(stream).await
    }
}

impl<S, P, C, F, T> ClientBuildParts<S, P, C, F, T>
where
    T: ClientStream,
{
    /// Establish a connection over a supplied stream.
    pub(crate) async fn connect_with(
        self,
        stream: T,
    ) -> Result<WireframeClient<S, RewindStream<T>, C, F>, ClientError>
    where
        S: Serializer + Send + Sync,
        P: Encode + Send + Sync + 'static,
        C: Send + 'static,
        F: FrameCodec,
    {
        self.establish_stream(async { Ok::<T, ClientError>(stream) })
            .await
    }

    /// Run preamble exchange and construct the framed client over `stream`.
    async fn establish_stream<E, Fut>(
        self,
        stream: Fut,
    ) -> Result<WireframeClient<S, RewindStream<T>, C, F>, ClientError>
    where
        S: Serializer + Send + Sync,
        P: Encode + Send + Sync + 'static,
        C: Send + 'static,
        F: FrameCodec,
        E: Into<ClientError>,
        Fut: std::future::Future<Output = Result<T, E>>,
    {
        self.validate_fragmentation_budget()?;
        let mut transport = stream.await.map_err(Into::into)?;
        let leftover = match self.preamble_config {
            Some(config) => {
                perform_preamble_exchange(&mut transport, config, self.preamble_timeout).await?
            }
            None => Vec::new(),
        };

        let codec = self.codec;
        let mut framed = Framed::new(
            RewindStream::new(leftover, transport),
            client_framing(&codec),
        );
        let initial_read_buffer_capacity =
            core::cmp::min(initial_read_buffer_capacity(), codec.max_frame_length());
        framed
            .read_buffer_mut()
            .reserve(initial_read_buffer_capacity);

        let connection_state = if let Some(ref setup) = self.lifecycle_hooks.connect {
            Some(setup().await)
        } else {
            None
        };
        let assembly = ClientAssembly::new(
            self.envelope_ops,
            self.fragmentation,
            self.message_assembler,
            codec.max_frame_length(),
        );

        Ok(WireframeClient {
            framed,
            serializer: self.serializer,
            codec,
            connection_state,
            on_disconnect: self.lifecycle_hooks.disconnect,
            on_error: self.lifecycle_hooks.error,
            request_hooks: self.request_hooks,
            tracing_config: self.tracing_config,
            correlation_counter: AtomicU64::new(1),
            assembly,
        })
    }

    /// Reject a fragmentation configuration the connection codec cannot carry.
    fn validate_fragmentation_budget(&self) -> Result<(), ClientError>
    where
        F: FrameCodec,
    {
        let Some(config) = self.fragmentation else {
            return Ok(());
        };
        let encoded_fragment = config.encoded_fragment_ceiling();
        let limit = self.codec.max_payload_length();
        if encoded_fragment > limit {
            return Err(ClientError::IncompatibleFragmentation {
                encoded_fragment,
                limit,
            });
        }
        Ok(())
    }
}

/// Open a TCP socket and apply the configured options before connecting.
async fn open_tcp_stream(
    addr: SocketAddr,
    socket_options: &super::SocketOptions,
) -> Result<TcpStream, ClientError> {
    let socket = if addr.is_ipv4() {
        TcpSocket::new_v4()?
    } else {
        TcpSocket::new_v6()?
    };
    socket_options.apply(&socket)?;
    Ok(socket.connect(addr).await?)
}
