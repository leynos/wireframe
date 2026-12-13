//! Preamble configuration methods for `WireframeClientBuilder`.
//!
//! [`for_stream`](WireframeClientBuilder::for_stream) selects the stream type
//! the preamble callbacks read from and must be called before any callback is
//! registered; registering a callback first panics in every profile. The
//! callback setters live in `preamble_builder.rs`, and the exchange that runs
//! them against the stream lives in `preamble_exchange.rs`.

use bincode::Encode;

use super::WireframeClientBuilder;
use crate::{
    client::{
        ClientStream,
        preamble_exchange::{PreambleConfig, retype_preamble},
    },
    serializer::Serializer,
};

impl<S, P, C, F, T> WireframeClientBuilder<S, P, C, F, T>
where
    S: Serializer + Send + Sync,
{
    /// Configure a preamble to send before exchanging frames.
    ///
    /// The preamble is written to the server immediately after establishing
    /// the connection, before the framing layer begins. Use
    /// [`on_preamble_success`](Self::on_preamble_success) to read the server's
    /// response and [`preamble_timeout`](Self::preamble_timeout) to bound the
    /// exchange.
    ///
    /// The exchange has a
    /// [`DEFAULT_PREAMBLE_TIMEOUT`](crate::preamble::DEFAULT_PREAMBLE_TIMEOUT)
    /// deadline unless
    /// [`preamble_timeout`](Self::preamble_timeout) or
    /// [`disable_preamble_timeout`](Self::disable_preamble_timeout) changes
    /// it. That setting is independent of this method's position in the
    /// builder chain, so either order keeps it. Selecting a preamble clears
    /// any reply or failure handler registered for a previous preamble type,
    /// while keeping the selected stream type.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::client::WireframeClientBuilder;
    ///
    /// #[derive(bincode::Encode)]
    /// struct MyPreamble {
    ///     version: u16,
    /// }
    ///
    /// let builder = WireframeClientBuilder::new().with_preamble(MyPreamble { version: 1 });
    /// let _ = builder;
    /// ```
    #[must_use]
    pub fn with_preamble<Q>(self, preamble: Q) -> WireframeClientBuilder<S, Q, C, F, T>
    where
        Q: Encode + Send + Sync + 'static,
    {
        WireframeClientBuilder {
            serializer: self.serializer,
            codec: self.codec,
            socket_options: self.socket_options,
            preamble_config: Some(PreambleConfig::new(preamble)),
            preamble_timeout: self.preamble_timeout,
            lifecycle_hooks: self.lifecycle_hooks,
            request_hooks: self.request_hooks,
            tracing_config: self.tracing_config,
            fragmentation: self.fragmentation,
            message_assembler: self.message_assembler,
            envelope_ops: self.envelope_ops,
        }
    }

    /// Select a caller-supplied stream type instead of the default `TcpStream`.
    ///
    /// Call this before [`with_preamble`](Self::with_preamble) and before
    /// registering preamble callbacks. A callback is typed for the stream it
    /// reads from, so it cannot be moved to another stream type. Registering a
    /// callback before this method is a programming error and panics in every
    /// build profile. The preamble value, its timeout, and every other builder
    /// setting are kept.
    ///
    /// Use [`connect_with`](Self::connect_with) to connect over the selected
    /// stream.
    ///
    /// # Examples
    ///
    /// ```
    /// use tokio::io::DuplexStream;
    /// use wireframe::client::WireframeClientBuilder;
    ///
    /// let builder = WireframeClientBuilder::new().for_stream::<DuplexStream>();
    /// let _ = builder;
    /// ```
    #[must_use]
    pub fn for_stream<W>(self) -> WireframeClientBuilder<S, P, C, F, W>
    where
        W: ClientStream + 'static,
    {
        WireframeClientBuilder {
            serializer: self.serializer,
            codec: self.codec,
            socket_options: self.socket_options,
            preamble_config: self.preamble_config.map(retype_preamble),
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

#[cfg(test)]
mod tests {
    //! Ordering tests for the stream selector.

    use futures::FutureExt;
    use tokio::io::DuplexStream;

    use super::WireframeClientBuilder;

    /// A callback registered before `for_stream` must not be discarded.
    #[test]
    #[should_panic(expected = "for_stream must be called before registering preamble callbacks")]
    fn for_stream_rejects_a_callback_registered_first() {
        let _builder = WireframeClientBuilder::new()
            .with_preamble(7_u8)
            .on_preamble_success(|_preamble, _stream| async { Ok(Vec::new()) }.boxed())
            .for_stream::<DuplexStream>();
    }
}
