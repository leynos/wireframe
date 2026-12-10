//! Connection establishment for `WireframeClientBuilder`.
//!
//! [`connect`](WireframeClientBuilder::connect) opens a TCP connection and is
//! available only while the builder's stream type is `TcpStream`; it returns a
//! client over [`RewindStream<TcpStream>`](crate::rewind_stream::RewindStream).
//! [`connect_with`](WireframeClientBuilder::connect_with) runs over any
//! caller-supplied [`ClientStream`]. Both reduce the builder to the shared
//! connection parts in `connect_parts.rs` and delegate socket or stream setup
//! to them.

use std::{net::SocketAddr, time::Instant};

use bincode::Encode;
use tracing::Instrument;

use super::WireframeClientBuilder;
use crate::{
    client::{
        ClientError,
        ClientStream,
        WireframeClient,
        tracing_helpers::{connect_span, connect_with_span, emit_timing_event},
        tracing_timing::ClientOperation,
    },
    codec::FrameCodec,
    rewind_stream::RewindStream,
    serializer::Serializer,
};

impl<S, P, C, F> WireframeClientBuilder<S, P, C, F, tokio::net::TcpStream>
where
    S: Serializer + Send + Sync,
    P: Encode + Send + Sync + 'static,
    C: Send + 'static,
    F: FrameCodec,
{
    /// Establish a TCP connection and return a configured client.
    ///
    /// If a preamble is configured, it is written to the server before the
    /// framing layer is established. The success callback (if registered) is
    /// invoked after writing the preamble and may read the server's response.
    /// If a connection setup hook is registered, it is invoked after the
    /// preamble exchange succeeds.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError`] if socket configuration, connection, or
    /// preamble exchange fails.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use std::net::SocketAddr;
    ///
    /// use wireframe::client::{ClientError, WireframeClient};
    ///
    /// # #[tokio::main]
    /// # async fn main() -> Result<(), ClientError> {
    /// let addr: SocketAddr = "127.0.0.1:9000".parse().expect("valid socket address");
    /// let _client = WireframeClient::builder().connect(addr).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn connect(
        self,
        addr: SocketAddr,
    ) -> Result<WireframeClient<S, RewindStream<tokio::net::TcpStream>, C, F>, ClientError> {
        let span = connect_span(&self.tracing_config, &addr.to_string());
        let timing_start = self
            .tracing_config
            .timing_enabled(ClientOperation::Connect)
            .then(Instant::now);

        async {
            let result = self.into_parts().connect(addr).await;
            emit_timing_event(timing_start);
            result
        }
        .instrument(span)
        .await
    }
}

impl<S, P, C, F, T> WireframeClientBuilder<S, P, C, F, T>
where
    S: Serializer + Send + Sync,
    P: Encode + Send + Sync + 'static,
    C: Send + 'static,
    F: FrameCodec,
    T: ClientStream + 'static,
{
    /// Establish a connection over the caller-supplied stream.
    ///
    /// The stream type is the builder's stream type: `TcpStream` unless
    /// [`for_stream`](Self::for_stream) selected another transport. No TCP
    /// socket is opened: the client takes exclusive protocol ownership of
    /// `stream`, runs the configured preamble exchange over it, and then
    /// frames the connection. Any
    /// [`SocketOptions`](crate::client::SocketOptions) on the builder are
    /// ignored, because there is no socket to configure.
    ///
    /// The return type keeps the stream generic. Use
    /// [`into_transport`](WireframeClient::into_transport) to recover it with
    /// the bytes the framing layer has buffered.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError`] if the preamble exchange fails.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use tokio::io::DuplexStream;
    /// use wireframe::client::{ClientError, WireframeClient};
    ///
    /// # async fn connect(stream: DuplexStream) -> Result<(), ClientError> {
    /// let _client = WireframeClient::builder()
    ///     .for_stream::<DuplexStream>()
    ///     .connect_with(stream)
    ///     .await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn connect_with(
        self,
        stream: T,
    ) -> Result<WireframeClient<S, RewindStream<T>, C, F>, ClientError> {
        let span = connect_with_span(&self.tracing_config);
        let timing_start = self
            .tracing_config
            .timing_enabled(ClientOperation::Connect)
            .then(Instant::now);

        async {
            let result = self.into_parts().connect_with(stream).await;
            emit_timing_event(timing_start);
            result
        }
        .instrument(span)
        .await
    }
}
