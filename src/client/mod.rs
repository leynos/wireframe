//! Client runtime for wireframe connections.
//!
//! This module provides a configurable client runtime that mirrors the
//! server's framing and serialization layers. The client supports connection
//! lifecycle hooks that mirror the server's hooks, enabling consistent
//! instrumentation across both ends of a wireframe connection.
//!
//! `framed_frame`, `routed_messaging`, `routed_response_stream` and
//! `unsolicited` add opt-in routed operations beside the strict
//! `call_correlated` and `call_streaming` methods. Routed calls and streams
//! classify each inbound packet and deliver frames no reply claims to a
//! caller-owned sink instead of failing the operation.

use std::{io, sync::Arc};

use futures::future::BoxFuture;
use tokio::net::TcpStream;

mod assembly;
mod builder;
mod codec_config;
mod config;
mod connect_parts;
mod connection_state;
mod error;
mod frame_hooks;
mod frame_origin;
mod framed_frame;
mod hook_error;
mod hooks;
mod messaging;
pub mod multiplex;
mod operation_helpers;
#[cfg(test)]
mod payload_observer;
#[cfg(feature = "pool")]
mod pool;
mod preamble_builder;
mod preamble_error;
mod preamble_exchange;
mod response_stream;
mod routed_messaging;
mod routed_response_stream;
mod runtime;
mod send_pipeline;
mod send_streaming;
mod socket_option_methods;
mod streaming;
mod streaming_helpers;
mod tcp_transport;
mod tracing_config;
mod tracing_helpers;
mod tracing_timing;
mod transport;
mod unsolicited;
mod unsolicited_sink;

pub use builder::WireframeClientBuilder;
pub use codec_config::ClientCodecConfig;
pub use config::SocketOptions;
pub use error::{ClientError, ClientProtocolError, ClientWireframeError};
pub use frame_hooks::{
    InboundFrameContext,
    OutboundFrameContext,
    TryAfterReceiveHook,
    TryBeforeSendHook,
};
pub use frame_origin::{FrameDirection, FrameOrigin};
pub use hook_error::ClientHookError;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use hooks::benchmark_run_before_send_hooks;
pub use hooks::{
    AfterReceiveHook,
    BeforeSendHook,
    ClientConnectionSetupHandler,
    ClientConnectionTeardownHandler,
    ClientErrorHandler,
};
pub use multiplex::{
    FrameCorrelation,
    MultiplexConfig,
    MultiplexDriver,
    MultiplexHandle,
    multiplex,
};
#[cfg(all(feature = "pool", any(test, feature = "test-support")))]
pub use pool::PoolAcquisitionStrategy;
#[cfg(feature = "pool")]
pub use pool::{
    ClientPoolConfig,
    PoolFairnessPolicy,
    PoolHandle,
    PoolTaskChurn,
    PoolTaskChurnObserver,
    PooledClientLease,
    WireframeClientPool,
};
pub use preamble_error::PreambleExchangeError;
pub use response_stream::ResponseStream;
pub use routed_response_stream::RoutedResponseStream;
pub use runtime::{ClientStream, WireframeClient};
pub use send_streaming::{ChunkInfo, SendStreamingConfig, SendStreamingOutcome};
pub use streaming_helpers::{StreamingResponseExt, TypedResponseStream};
pub use tracing_config::TracingConfig;
pub use unsolicited::{CorrelationClassifier, InboundClass, InboundClassifier, UnsolicitedRouter};
pub use unsolicited_sink::UnsolicitedSinkError;

/// Handler invoked after the client successfully writes its preamble.
///
/// The handler receives the sent preamble and a mutable reference to the
/// client stream. It may read the server's response preamble from the stream.
/// Any leftover bytes (read beyond the server's response) must be returned so
/// they can be replayed before framed communication begins.
///
/// `P` is the preamble type and `T` is the stream the handler reads from. The
/// builder's stream type defaults to `TcpStream`; call
/// [`for_stream`](WireframeClientBuilder::for_stream) before registering the
/// handler to run it over a caller-supplied transport.
///
/// An [`io::Error`] is reported as [`ClientError::PreambleRead`]. Use
/// [`ClientPreambleReplyHandler`] to report a protocol-defined rejection
/// without constructing an I/O error.
///
/// # Example
///
/// ```ignore
/// use futures::FutureExt;
/// use tokio::net::TcpStream;
/// use wireframe::preamble::read_preamble;
///
/// let handler = |_preamble: &MyPreamble, stream: &mut TcpStream| {
///     async move {
///         let (response, leftover) = read_preamble::<_, ServerAck>(stream).await?;
///         // Validate response...
///         Ok(leftover)
///     }
///     .boxed()
/// };
/// ```
pub type ClientPreambleSuccessHandler<P, T = TcpStream> = Arc<
    dyn for<'a> Fn(&'a P, &'a mut T) -> BoxFuture<'a, io::Result<Vec<u8>>> + Send + Sync + 'static,
>;

/// Handler invoked after the client writes its preamble, with typed rejection.
///
/// This is the reply-handler form behind
/// [`WireframeClientBuilder::on_preamble_reply`]. It has the same contract as
/// [`ClientPreambleSuccessHandler`]: it receives the sent preamble and the
/// stream, and returns any bytes read beyond the server's reply for replay.
///
/// Returning [`PreambleExchangeError::Io`] surfaces
/// [`ClientError::PreambleRead`]. Returning
/// [`PreambleExchangeError::Rejected`] surfaces
/// [`ClientError::PreambleRejected`], retaining the protocol-defined error as
/// its source.
pub type ClientPreambleReplyHandler<P, T = TcpStream> = Arc<
    dyn for<'a> Fn(&'a P, &'a mut T) -> BoxFuture<'a, Result<Vec<u8>, PreambleExchangeError>>
        + Send
        + Sync
        + 'static,
>;

/// Handler invoked when the client preamble exchange fails.
///
/// The handler receives the error and a mutable reference to the client
/// stream, allowing it to log or send an error response before the connection
/// closes.
pub type ClientPreambleFailureHandler<T = TcpStream> = Arc<
    dyn for<'a> Fn(&'a ClientError, &'a mut T) -> BoxFuture<'a, io::Result<()>>
        + Send
        + Sync
        + 'static,
>;

#[cfg(test)]
mod tests;
// weave: run 'weave explain src/client/mod.rs' for per-hunk detail, 'weave check' to verify your
// resolution
// weave: run 'weave explain src/client/mod.rs' for per-hunk detail, 'weave check' to verify your
// resolution
