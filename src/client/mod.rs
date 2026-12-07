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
#[cfg(feature = "pool")]
mod pool;
mod preamble_builder;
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
pub use response_stream::ResponseStream;
pub use routed_response_stream::RoutedResponseStream;
pub use runtime::WireframeClient;
pub use send_streaming::{SendStreamingConfig, SendStreamingOutcome};
pub use streaming_helpers::{StreamingResponseExt, TypedResponseStream};
pub use tracing_config::TracingConfig;
pub use unsolicited::{CorrelationClassifier, InboundClass, InboundClassifier, UnsolicitedRouter};
pub use unsolicited_sink::UnsolicitedSinkError;

/// Handler invoked after the client successfully writes its preamble.
///
/// The handler receives the sent preamble and a mutable reference to the TCP
/// stream. It may read the server's response preamble from the stream. Any
/// leftover bytes (read beyond the server's response) must be returned so they
/// can be replayed before framed communication begins.
///
/// # Example
///
/// ```ignore
/// use futures::FutureExt;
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
pub type ClientPreambleSuccessHandler<T> = Arc<
    dyn for<'a> Fn(&'a T, &'a mut TcpStream) -> BoxFuture<'a, io::Result<Vec<u8>>>
        + Send
        + Sync
        + 'static,
>;

/// Handler invoked when the client preamble exchange fails.
///
/// The handler receives the error and a mutable reference to the TCP stream,
/// allowing it to log or send an error response before the connection closes.
pub type ClientPreambleFailureHandler = Arc<
    dyn for<'a> Fn(&'a ClientError, &'a mut TcpStream) -> BoxFuture<'a, io::Result<()>>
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
