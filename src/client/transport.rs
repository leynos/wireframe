//! Consuming transport operations for the client runtime.
//!
//! These methods end framed ownership of the connection. `close` shuts the
//! connection down, while `into_transport` hands the raw stream and its exact
//! unread bytes back to the caller so another protocol phase can own it.

use std::time::Instant;

use futures::SinkExt;
use tracing::Instrument;

use super::{
    ClientError,
    ClientStream,
    WireframeClient,
    hooks::{ClientConnectionTeardownHandler, ClientErrorHandler},
    tracing_helpers::{close_span, emit_timing_event, into_transport_span},
    tracing_timing::ClientOperation,
};
use crate::{codec::FrameCodec, rewind_stream::RewindStream, serializer::Serializer};

impl<S, T, C, F> WireframeClient<S, RewindStream<T>, C, F>
where
    S: Serializer + Send + Sync,
    T: ClientStream,
    F: FrameCodec,
{
    /// Access the rewind stream wrapper.
    ///
    /// This provides access to the [`RewindStream`] that wraps the transport,
    /// which may contain leftover bytes from preamble exchange.
    #[must_use]
    pub fn rewind_stream(&self) -> &RewindStream<T> { self.framed.get_ref() }
}

impl<S, T, C, F> WireframeClient<S, RewindStream<T>, C, F>
where
    S: Serializer + Send + Sync,
    T: ClientStream,
    C: Send + 'static,
    F: FrameCodec,
{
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
            run_teardown(self.connection_state.take(), self.on_disconnect.as_ref()).await;
            emit_timing_event(timing_start);
        }
        .instrument(span)
        .await;
    }

    /// Surrender the transport with the bytes the framing layer has buffered.
    ///
    /// This consumes the client without closing the connection. It first
    /// flushes every frame the codec has already encoded, so the peer observes
    /// all accepted outbound bytes before the raw phase starts. It then runs
    /// the registered teardown hook, exactly as [`close`](Self::close) does;
    /// the stream itself stays open and is returned to the caller.
    ///
    /// The returned bytes are exactly what has been read from the peer but not
    /// yet consumed as frames, in wire order: bytes buffered by the framing
    /// layer come first, followed by any preamble leftover the framing layer
    /// has not read yet. Reading them before the returned stream continues at
    /// the protocol boundary the caller chooses; wireframe does not interpret
    /// them. A custom [`FrameCodec`] whose decoder consumes part of a frame
    /// without delivering it cannot return those bytes; the default client
    /// codec leaves every incomplete frame in the buffer.
    ///
    /// A flush failure returns [`ClientError`] after the teardown hook runs.
    /// The transport is dropped in that case, because the connection can no
    /// longer be handed over with a known write position.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError`] when flushing buffered frames fails.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use tokio::io::{AsyncReadExt, DuplexStream};
    /// use wireframe::client::{ClientError, WireframeClient};
    ///
    /// # async fn hand_over(stream: DuplexStream) -> Result<(), ClientError> {
    /// let client = WireframeClient::builder()
    ///     .for_stream::<DuplexStream>()
    ///     .connect_with(stream)
    ///     .await?;
    /// let (mut stream, unread) = client.into_transport().await?;
    /// let mut byte = [0_u8; 1];
    /// if unread.is_empty() {
    ///     stream.read_exact(&mut byte).await?;
    /// } else {
    ///     byte[0] = unread[0];
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub async fn into_transport(self) -> Result<(T, Vec<u8>), ClientError> {
        let Self {
            mut framed,
            mut connection_state,
            on_disconnect,
            on_error,
            tracing_config,
            ..
        } = self;
        let span = into_transport_span(&tracing_config);
        let timing_start = tracing_config
            .timing_enabled(ClientOperation::IntoTransport)
            .then(Instant::now);

        async move {
            if let Err(error) = SinkExt::<F::Frame>::flush(&mut framed).await {
                let client_error = ClientError::from(error);
                // Release the transport before hooks or teardown can observe
                // it, so they may wait for the peer to see the close.
                drop(framed.into_parts());
                invoke_error_handler(on_error.as_ref(), &client_error).await;
                run_teardown(connection_state.take(), on_disconnect.as_ref()).await;
                emit_timing_event(timing_start);
                return Err(client_error);
            }

            let parts = framed.into_parts();
            let (stream, rewind_leftover) = parts.io.into_parts();
            let unread = unread_bytes(&parts.read_buf, rewind_leftover);

            run_teardown(connection_state.take(), on_disconnect.as_ref()).await;
            emit_timing_event(timing_start);
            Ok((stream, unread))
        }
        .instrument(span)
        .await
    }
}

/// Assemble the hand-over bytes in wire order.
///
/// Bytes already consumed from the stream into the framing buffer were read
/// first, so they precede any preamble leftover the framed reader never
/// touched.
fn unread_bytes(read_buf: &[u8], rewind_leftover: Vec<u8>) -> Vec<u8> {
    let mut unread = read_buf.to_vec();
    unread.extend(rewind_leftover);
    unread
}

/// Invoke a registered client error hook, if any.
async fn invoke_error_handler(registered: Option<&ClientErrorHandler>, error: &ClientError) {
    if let Some(handler) = registered {
        handler(error).await;
    }
}

/// Run a registered client teardown hook at most once.
async fn run_teardown<C>(state: Option<C>, handler: Option<&ClientConnectionTeardownHandler<C>>) {
    if let (Some(setup_state), Some(teardown)) = (state, handler) {
        teardown(setup_state).await;
    }
}

#[cfg(test)]
#[path = "transport_tests.rs"]
mod tests;
