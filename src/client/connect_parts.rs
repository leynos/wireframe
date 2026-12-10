//! Shared connection construction parts for single and pooled clients.
//!
//! This module centralizes socket setup, preamble exchange, codec
//! configuration, and lifecycle hook execution so single-connection clients
//! and pooled connections share the exact same physical-connection semantics.

use std::{net::SocketAddr, sync::atomic::AtomicU64, time::Duration};

use bincode::Encode;
use tokio::net::{TcpSocket, TcpStream};
use tokio_util::codec::Framed;

use super::{
    ClientCodecConfig,
    ClientError,
    WireframeClient,
    hooks::{LifecycleHooks, RequestHooks},
    preamble_exchange::{PreambleConfig, perform_preamble_exchange},
    runtime::client_framing,
    tracing_config::TracingConfig,
};
use crate::{codec::FrameCodec, rewind_stream::RewindStream, serializer::Serializer};

/// Initial read-buffer hint bounded by the configured maximum frame length.
// Equivalent mutant: the value only sizes a `reserve` hint on the private
// `Framed` read buffer. No client API exposes that capacity, and it neither
// sets nor enforces frame limits (the codec's own halves do that) nor changes which
// frames are decoded, so no behavioural test can distinguish the mutants.
#[cfg_attr(test, mutants::skip)]
const fn initial_read_buffer_capacity() -> usize { 64 * 1024 }

/// Cloneable connection recipe used by pooled reconnect paths.
pub(crate) struct ClientBuildParts<S, P, C, F = ClientCodecConfig> {
    /// Serializer cloned into each reconnect attempt.
    pub(crate) serializer: S,
    /// Frame codec shared by pooled and direct clients.
    pub(crate) codec: F,
    /// Socket options applied before each TCP connection.
    pub(crate) socket_options: super::SocketOptions,
    /// Optional preamble exchange performed before framing starts.
    pub(crate) preamble_config: Option<PreambleConfig<P>>,
    /// Deadline for the preamble write and reply handler, applied only when a
    /// preamble is configured.
    pub(crate) preamble_timeout: Option<Duration>,
    /// Connection setup and teardown callbacks with their state type.
    pub(crate) lifecycle_hooks: LifecycleHooks<C>,
    /// Request-level callbacks copied into the resulting client.
    pub(crate) request_hooks: RequestHooks<C>,
    /// Span and timing configuration copied into the resulting client.
    pub(crate) tracing_config: TracingConfig,
}

impl<S, P, C, F> Clone for ClientBuildParts<S, P, C, F>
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
        }
    }
}

impl<S, P, C, F> ClientBuildParts<S, P, C, F>
where
    S: Serializer + Send + Sync,
    P: Encode + Send + Sync + 'static,
    C: Send + 'static,
    F: FrameCodec,
{
    /// Establish one physical client connection from the captured recipe.
    pub(crate) async fn connect(
        self,
        addr: SocketAddr,
    ) -> Result<WireframeClient<S, RewindStream<TcpStream>, C, F>, ClientError> {
        let socket = if addr.is_ipv4() {
            TcpSocket::new_v4()?
        } else {
            TcpSocket::new_v6()?
        };
        self.socket_options.apply(&socket)?;
        let mut stream = socket.connect(addr).await?;

        let leftover = if let Some(config) = self.preamble_config {
            perform_preamble_exchange(&mut stream, config, self.preamble_timeout).await?
        } else {
            Vec::new()
        };

        let codec = self.codec;
        let mut framed = Framed::new(RewindStream::new(leftover, stream), client_framing(&codec));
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
        })
    }
}
