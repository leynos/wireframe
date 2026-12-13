//! Preamble callback methods for the wireframe client builder.
//!
//! The callbacks here are typed for the builder's stream type. It defaults to
//! [`TcpStream`](tokio::net::TcpStream); call
//! [`for_stream`](WireframeClientBuilder::for_stream) first to run them over a
//! caller-supplied transport.

use std::{io, time::Duration};

use bincode::Encode;
use futures::future::BoxFuture;

use super::{ClientError, ClientStream, PreambleExchangeError, WireframeClientBuilder};
use crate::serializer::Serializer;

impl<S, P, C, F, T> WireframeClientBuilder<S, P, C, F, T>
where
    S: Serializer + Send + Sync,
{
    /// Configure a timeout for the preamble exchange.
    ///
    /// The deadline covers the whole exchange: writing the preamble and
    /// running the success callback, which may wait for the server's reply.
    /// It is independent of builder call order, so setting it before
    /// [`with_preamble`](Self::with_preamble) keeps the value, and a later
    /// preamble selection preserves it. A new builder starts with
    /// [`DEFAULT_PREAMBLE_TIMEOUT`](crate::preamble::DEFAULT_PREAMBLE_TIMEOUT);
    /// call [`disable_preamble_timeout`](Self::disable_preamble_timeout) to
    /// remove the bound. The last call to either setter wins.
    ///
    /// The deadline applies only when a preamble is configured. TCP connect
    /// and the [`on_preamble_failure`](Self::on_preamble_failure) callback run
    /// outside it. Bound those with an outer `tokio::time::timeout` around
    /// `connect`; cancelling that future also cancels the exchange, but it
    /// does not guarantee that the failure callback runs.
    ///
    /// Values below 1 ms are clamped to 1 ms to avoid immediate expiry.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use wireframe::client::WireframeClientBuilder;
    ///
    /// #[derive(bincode::Encode)]
    /// struct MyPreamble(u8);
    ///
    /// // The deadline survives regardless of which method is called first.
    /// let builder = WireframeClientBuilder::new()
    ///     .preamble_timeout(Duration::from_secs(1))
    ///     .with_preamble(MyPreamble(1));
    /// let _ = builder;
    /// ```
    #[must_use]
    pub fn preamble_timeout(mut self, duration: Duration) -> Self {
        let normalized = duration.max(Duration::from_millis(1));
        self.preamble_timeout = Some(normalized);
        self
    }

    /// Disable the default preamble exchange deadline.
    ///
    /// A new builder bounds the preamble exchange with
    /// [`DEFAULT_PREAMBLE_TIMEOUT`](crate::preamble::DEFAULT_PREAMBLE_TIMEOUT).
    /// This method removes that bound, so a peer that accepts the connection
    /// and never answers keeps `connect` waiting indefinitely. Prefer a longer
    /// [`preamble_timeout`](Self::preamble_timeout) unless the protocol needs
    /// unbounded waiting.
    ///
    /// The setting is order-independent and survives
    /// [`with_preamble`](Self::with_preamble). The last call to this method or
    /// [`preamble_timeout`](Self::preamble_timeout) wins.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::client::WireframeClientBuilder;
    ///
    /// let builder = WireframeClientBuilder::new().disable_preamble_timeout();
    /// let _ = builder;
    /// ```
    #[must_use]
    pub const fn disable_preamble_timeout(mut self) -> Self {
        self.preamble_timeout = None;
        self
    }
}

impl<S, P, C, F, T> WireframeClientBuilder<S, P, C, F, T>
where
    S: Serializer + Send + Sync,
    P: Encode + Send + Sync + 'static,
    T: ClientStream + 'static,
{
    /// Register a handler invoked after the preamble is successfully written.
    ///
    /// The handler receives the sent preamble and a mutable reference to the
    /// stream it reads from. It may read the server's response preamble from
    /// the stream. Any leftover bytes (read beyond the server's response) must
    /// be returned so they can be replayed before framed communication begins.
    ///
    /// A handler that returns an [`io::Error`] is reported as
    /// [`ClientError::PreambleRead`]. Use
    /// [`on_preamble_reply`](Self::on_preamble_reply) to report a
    /// protocol-defined rejection without wrapping it in an I/O error.
    ///
    /// Calling [`with_preamble`](Self::with_preamble) afterwards clears the
    /// handler. This method and [`on_preamble_reply`](Self::on_preamble_reply)
    /// share one slot, so the last one called wins.
    ///
    /// # Examples
    ///
    /// ```
    /// use futures::FutureExt;
    /// use tokio::net::TcpStream;
    /// use wireframe::client::WireframeClientBuilder;
    ///
    /// #[derive(bincode::Encode)]
    /// struct MyPreamble(u8);
    ///
    /// let builder = WireframeClientBuilder::new()
    ///     .with_preamble(MyPreamble(1))
    ///     .on_preamble_success(|_preamble, _stream: &mut TcpStream| {
    ///         async move {
    ///             // Read server response if needed...
    ///             Ok(Vec::new()) // No leftover bytes
    ///         }
    ///         .boxed()
    ///     });
    /// let _ = builder;
    /// ```
    #[must_use]
    pub fn on_preamble_success<H>(mut self, handler: H) -> Self
    where
        H: for<'a> Fn(&'a P, &'a mut T) -> BoxFuture<'a, io::Result<Vec<u8>>>
            + Send
            + Sync
            + 'static,
    {
        if let Some(ref mut config) = self.preamble_config {
            config.set_success_handler(handler);
        }
        self
    }

    /// Register a reply handler that can report a typed protocol rejection.
    ///
    /// This method has the same read contract as
    /// [`on_preamble_success`](Self::on_preamble_success): the handler receives
    /// the sent preamble and the stream, and must return any bytes read
    /// beyond the server's reply so they can be replayed before framed
    /// communication begins. It differs in its error type:
    ///
    /// - [`PreambleExchangeError::Io`] is reported as [`ClientError::PreambleRead`], exactly as a
    ///   legacy handler's [`io::Error`] is.
    /// - [`PreambleExchangeError::Rejected`] is reported as [`ClientError::PreambleRejected`],
    ///   carrying the protocol-defined error as its source. Callers can match it without
    ///   downcasting an I/O error.
    ///
    /// Calling [`with_preamble`](Self::with_preamble) afterwards clears the
    /// handler. This method and
    /// [`on_preamble_success`](Self::on_preamble_success) share one slot, so
    /// the last one called wins.
    ///
    /// # Examples
    ///
    /// ```
    /// use futures::FutureExt;
    /// use wireframe::client::{PreambleExchangeError, WireframeClientBuilder};
    ///
    /// #[derive(bincode::Encode)]
    /// struct MyPreamble(u8);
    ///
    /// let builder = WireframeClientBuilder::new()
    ///     .with_preamble(MyPreamble(1))
    ///     .on_preamble_reply(|_preamble, _stream| {
    ///         async move {
    ///             // Read the server's reply, then report a protocol refusal.
    ///             Err::<Vec<u8>, _>(PreambleExchangeError::rejected("status 3"))
    ///         }
    ///         .boxed()
    ///     });
    /// let _ = builder;
    /// ```
    #[must_use]
    pub fn on_preamble_reply<H>(mut self, handler: H) -> Self
    where
        H: for<'a> Fn(&'a P, &'a mut T) -> BoxFuture<'a, Result<Vec<u8>, PreambleExchangeError>>
            + Send
            + Sync
            + 'static,
    {
        if let Some(ref mut config) = self.preamble_config {
            config.set_reply_handler(handler);
        }
        self
    }

    /// Register a handler invoked when the preamble exchange fails.
    ///
    /// The handler receives the error and a mutable reference to the stream it
    /// reads from, allowing it to log or send an error response before the
    /// connection closes. It runs outside the preamble deadline.
    ///
    /// # Examples
    ///
    /// ```
    /// use futures::FutureExt;
    /// use tokio::net::TcpStream;
    /// use wireframe::client::WireframeClientBuilder;
    ///
    /// #[derive(bincode::Encode)]
    /// struct MyPreamble(u8);
    ///
    /// let builder = WireframeClientBuilder::new()
    ///     .with_preamble(MyPreamble(1))
    ///     .on_preamble_failure(|err, _stream: &mut TcpStream| {
    ///         async move {
    ///             eprintln!("Preamble failed: {err}");
    ///             Ok(())
    ///         }
    ///         .boxed()
    ///     });
    /// let _ = builder;
    /// ```
    #[must_use]
    pub fn on_preamble_failure<H>(mut self, handler: H) -> Self
    where
        H: for<'a> Fn(&'a ClientError, &'a mut T) -> BoxFuture<'a, io::Result<()>>
            + Send
            + Sync
            + 'static,
    {
        if let Some(ref mut config) = self.preamble_config {
            config.set_failure_handler(handler);
        }
        self
    }
}
