//! TCP-specific accessors and graceful shutdown for the client runtime.
//!
//! A client produced by
//! [`WireframeClientBuilder::connect`](super::WireframeClientBuilder::connect)
//! runs over a [`RewindStream`] wrapping a [`TcpStream`]. The methods here
//! apply only to that transport, whatever frame codec the client uses.

use std::time::Instant;

use futures::SinkExt;
use tokio::net::TcpStream;
use tracing::Instrument;

use super::{
    WireframeClient,
    tracing_helpers::{close_span, emit_timing_event},
    tracing_timing::ClientOperation,
};
use crate::{codec::FrameCodec, rewind_stream::RewindStream, serializer::Serializer};

impl<S, C, F> WireframeClient<S, RewindStream<TcpStream>, C, F>
where
    S: Serializer + Send + Sync,
    C: Send + 'static,
    F: FrameCodec,
{
    /// Access the underlying [`TcpStream`].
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
    /// let client = WireframeClient::builder().connect(addr).await?;
    /// let _stream = client.tcp_stream();
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn tcp_stream(&self) -> &TcpStream { self.framed.get_ref().inner() }

    /// Access the rewind stream wrapper.
    ///
    /// This provides access to the [`RewindStream`] that wraps the TCP stream,
    /// which may contain leftover bytes from preamble exchange.
    #[must_use]
    pub fn rewind_stream(&self) -> &RewindStream<TcpStream> { self.framed.get_ref() }

    /// Gracefully close the connection, invoking teardown hooks.
    ///
    /// This method attempts to flush any pending frames and send EOF to the
    /// peer. Both steps are best effort: a transport failure is discarded,
    /// because the connection is being abandoned either way, so a completed
    /// `close` does not prove that the peer received the frames or the EOF.
    ///
    /// The teardown hook runs after that attempt, whether or not it
    /// succeeded. If a teardown hook was registered via
    /// [`on_connection_teardown`](super::WireframeClientBuilder::on_connection_teardown),
    /// it is invoked with the connection state produced by the setup hook.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use std::net::SocketAddr;
    ///
    /// use wireframe::client::{ClientError, WireframeClient};
    ///
    /// struct Session {
    ///     id: u64,
    /// }
    ///
    /// # #[tokio::main]
    /// # async fn main() -> Result<(), ClientError> {
    /// let addr: SocketAddr = "127.0.0.1:9000".parse().expect("valid socket address");
    /// let client = WireframeClient::builder()
    ///     .on_connection_setup(|| async { Session { id: 42 } })
    ///     .on_connection_teardown(|session| async move {
    ///         println!("Session {} closed", session.id);
    ///     })
    ///     .connect(addr)
    ///     .await?;
    /// client.close().await;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn close(mut self) {
        let span = close_span(&self.tracing_config);
        let timing_start = self
            .tracing_config
            .timing_enabled(ClientOperation::Close)
            .then(Instant::now);

        async {
            // Flush pending frames and send EOF before teardown. Errors are
            // ignored since we're closing anyway. `SinkExt::<F::Frame>::close`
            // names the item because the sink is generic over what its
            // encoder accepts, leaving `close` nothing to infer from.
            drop(SinkExt::<F::Frame>::close(&mut self.framed).await);

            if let (Some(state), Some(handler)) =
                (self.connection_state.take(), &self.on_disconnect)
            {
                handler(state).await;
            }
            emit_timing_event(timing_start);
        }
        .instrument(span)
        .await;
    }
}
