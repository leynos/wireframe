//! Preamble configuration for [`WireframeServer`].
//!
//! [`WireframeServer::on_preamble_decode_success`] installs the legacy success
//! callback, and [`WireframeServer::on_preamble_decode_outcome`] installs an
//! outcome callback that can continue with a framed application or hand the
//! stream to a raw phase. Both fill the same success slot, so the last
//! registration takes effect. [`PreambleOutcome`] and the hand-over types are
//! defined in `src/server/handover.rs`.
//!
//! This module also registers an opt-in typed decoder paired with its rejection
//! handler. The connection spawner uses the typed pair in preference to legacy
//! failure handling; selecting `with_preamble` clears the configured pair and
//! legacy callbacks.

use core::marker::PhantomData;
use std::{io, sync::Arc, time::Duration};

use bincode::error::DecodeError;
use futures::future::BoxFuture;

use super::WireframeServer;

/// Callback that selects what follows a successfully decoded preamble.
///
/// This is the accepted-closure form of
/// [`PreambleOutcomeHandler`](crate::server::PreambleOutcomeHandler): the
/// setter wraps it in an `Arc`, so the bound names only the callable shape.
pub trait OutcomeCallback<T>:
    for<'a> Fn(&'a T, &'a mut PreambleWriteView<'a>) -> BoxFuture<'a, io::Result<PreambleOutcome>>
    + Send
    + Sync
    + 'static
{
}

impl<T, F> OutcomeCallback<T> for F where
    F: for<'a> Fn(
            &'a T,
            &'a mut PreambleWriteView<'a>,
        ) -> BoxFuture<'a, io::Result<PreambleOutcome>>
        + Send
        + Sync
        + 'static
{
}

/// Callback invoked when a legacy bincode preamble fails to decode.
///
/// This is the accepted-closure form of [`PreambleFailure`](crate::server::PreambleFailure),
/// which the setter wraps in an `Arc`.
pub trait FailureCallback:
    for<'a> Fn(&'a DecodeError, &'a mut tokio::net::TcpStream) -> BoxFuture<'a, io::Result<()>>
    + Send
    + Sync
    + 'static
{
}

impl<F> FailureCallback for F where
    F: for<'a> Fn(&'a DecodeError, &'a mut tokio::net::TcpStream) -> BoxFuture<'a, io::Result<()>>
        + Send
        + Sync
        + 'static
{
}

/// Default deadline for a connection preamble exchange.
///
/// [`WireframeServer::new`] and [`WireframeServer::from_app`] install this
/// bound so an unauthenticated preamble read cannot wait forever. Choose a
/// different deadline with [`WireframeServer::preamble_timeout`], or opt out
/// entirely with [`WireframeServer::disable_preamble_timeout`]. The client
/// starts with the same default.
///
/// # Examples
///
/// ```
/// use std::time::Duration;
///
/// use wireframe::server::DEFAULT_PREAMBLE_TIMEOUT;
///
/// assert_eq!(DEFAULT_PREAMBLE_TIMEOUT, Duration::from_secs(10));
/// ```
pub use crate::preamble::DEFAULT_PREAMBLE_TIMEOUT;
use crate::{
    app::Packet,
    codec::FrameCodec,
    preamble::{Preamble, PreambleDecoder, PreambleRejection},
    serializer::Serializer,
    server::{
        AppFactory,
        PreambleOutcome,
        PreambleSuccessHandler,
        PreambleSuccessSlot,
        PreambleWriteView,
        ServerState,
        preamble_strategy::paired_strategy,
    },
};

impl<F, T, S, Ser, Ctx, E, Codec> WireframeServer<F, T, S, Ser, Ctx, E, Codec>
where
    F: AppFactory<Ser, Ctx, E, Codec>,
    T: Preamble,
    S: ServerState,
    Ser: Serializer + Send + Sync,
    Ctx: Send + 'static,
    E: Packet,
    Codec: FrameCodec,
{
    /// Converts the server to use a custom preamble type implementing
    /// [`crate::preamble::Preamble`] for incoming connections.
    ///
    /// Calling this method drops any previously configured preamble handlers
    /// (both success and failure), including a paired typed decoder.
    ///
    /// # Examples
    ///
    /// ```
    /// use bincode::{Decode, Encode};
    /// use wireframe::{app::WireframeApp, server::WireframeServer};
    ///
    /// #[derive(Encode, Decode)]
    /// struct MyPreamble;
    ///
    /// let server = WireframeServer::new(|| -> WireframeApp { WireframeApp::default() })
    ///     .with_preamble::<MyPreamble>();
    /// ```
    #[must_use]
    pub fn with_preamble<P>(self) -> WireframeServer<F, P, S, Ser, Ctx, E, Codec>
    where
        P: Preamble,
    {
        WireframeServer {
            factory: self.factory,
            workers: self.workers,
            on_preamble_success: None,
            on_preamble_failure: None,
            preamble_strategy: None,
            ready_tx: self.ready_tx,
            backoff_config: self.backoff_config,
            preamble_timeout: self.preamble_timeout,
            state: self.state,
            _app: self._app,
            _preamble: PhantomData,
        }
    }

    /// Pair an opt-in preamble decoder with its typed rejection handler.
    ///
    /// The decoder receives raw bytes, starting with an empty buffer; the
    /// framework owns bounded reads and leftover replay. The existing success
    /// handler still runs after decoding. On rejection only this paired handler
    /// runs, taking precedence over the legacy failure callback regardless of
    /// registration order. Repeated calls replace the whole pair.
    ///
    /// Registration works before or after binding. Calling
    /// [`with_preamble`](Self::with_preamble) clears this pair and both legacy
    /// handlers. The preamble deadline covers reads only and is delivered as
    /// [`PreambleRejection::TimedOut`]. Shutdown can cancel either the read or
    /// the callback, abandoning a best-effort reply.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::{
    ///     app::WireframeApp,
    ///     preamble::{PreambleRejection, decode_bincode_prefix},
    ///     server::WireframeServer,
    /// };
    ///
    /// let server = WireframeServer::new(|| -> WireframeApp { WireframeApp::default() })
    ///     .with_preamble::<u8>()
    ///     .with_preamble_decoder(
    ///         |bytes: &[u8]| {
    ///             decode_bincode_prefix::<u8, u8>(bytes).try_map(|version| {
    ///                 if version == 1 {
    ///                     Ok(version)
    ///                 } else {
    ///                     Err(version)
    ///                 }
    ///             })
    ///         },
    ///         |rejection: &PreambleRejection<u8>, _stream| {
    ///             let _reason = rejection.reason();
    ///             Box::pin(async { Ok(()) })
    ///         },
    ///     );
    /// ```
    #[must_use]
    pub fn with_preamble_decoder<D, H>(mut self, decoder: D, handler: H) -> Self
    where
        D: PreambleDecoder<T>,
        H: for<'a> Fn(
                &'a PreambleRejection<D::Rejection>,
                &'a mut tokio::net::TcpStream,
            ) -> BoxFuture<'a, io::Result<()>>
            + Send
            + Sync
            + 'static,
    {
        self.preamble_strategy = Some(paired_strategy(decoder, Arc::new(handler)));
        self
    }

    /// Configure a timeout for reading the connection preamble.
    ///
    /// The timeout is applied around the preamble read only. When it elapses,
    /// the preamble decode failure handler is invoked (if registered) and the
    /// connection is closed. It does not bound the success or failure
    /// callbacks, nor application message handling after the handshake.
    ///
    /// Servers start with [`DEFAULT_PREAMBLE_TIMEOUT`]. This setter and
    /// [`disable_preamble_timeout`](Self::disable_preamble_timeout) override
    /// that default, and the last one called wins. Values below 1 ms are
    /// clamped to 1 ms, so passing [`Duration::ZERO`] still leaves a deadline;
    /// call the opt-out to remove the bound.
    ///
    /// The deadline covers the whole read, including the wait for the first
    /// byte, when the preamble is non-empty. With the default bincode decoder,
    /// a preamble that encodes to no bytes, such as `()`, is decoded from an
    /// empty buffer without reading anything, so the deadline is never reached
    /// for it. A typed decoder follows its own decode steps and may request
    /// bytes even for `()`. Any non-empty
    /// preamble is read before the server writes anything, so a client that
    /// waits for a server greeting blocks until an outer layer sends that
    /// greeting; the server does not speak first.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use wireframe::{app::WireframeApp, server::WireframeServer};
    ///
    /// let server = WireframeServer::new(|| -> WireframeApp { WireframeApp::default() })
    ///     .preamble_timeout(Duration::from_secs(1));
    /// ```
    #[must_use]
    pub fn preamble_timeout(mut self, timeout: Duration) -> Self {
        let normalized = timeout.max(Duration::from_millis(1));
        self.preamble_timeout = Some(normalized);
        self
    }

    /// Disable the default preamble read deadline.
    ///
    /// [`WireframeServer::new`] and [`WireframeServer::from_app`] bound the
    /// preamble read with [`DEFAULT_PREAMBLE_TIMEOUT`]. This method removes
    /// that bound, so a peer that never sends a preamble keeps its connection
    /// task alive indefinitely and can delay graceful drain. Prefer a longer
    /// [`preamble_timeout`](Self::preamble_timeout) unless the protocol needs
    /// unbounded waiting.
    ///
    /// This method only removes the deadline; it does not make the server speak
    /// first. `WireframeServer` reads the preamble before it writes anything,
    /// so a server-first protocol still needs its greeting from an outer layer
    /// that runs before the preamble read. Opting out restores the previous
    /// unbounded wait, including its availability risk.
    ///
    /// The last configuration call wins: calling
    /// [`preamble_timeout`](Self::preamble_timeout) afterwards re-enables a
    /// deadline.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::{app::WireframeApp, server::WireframeServer};
    ///
    /// let server = WireframeServer::new(|| -> WireframeApp { WireframeApp::default() })
    ///     .disable_preamble_timeout();
    /// ```
    #[must_use]
    pub const fn disable_preamble_timeout(mut self) -> Self {
        self.preamble_timeout = None;
        self
    }

    /// Register a handler invoked when the connection preamble decodes successfully.
    ///
    /// The handler must implement [`crate::server::PreambleSuccessHandler`].
    /// See [`crate::server::PreambleHandler`] for a ready-to-use alias.
    ///
    /// The handler is awaited before the connection is dispatched. If it
    /// returns an error, the error is logged and the connection is closed
    /// without invoking the application, so it can reject a peer after
    /// semantic validation.
    ///
    /// Use [`on_preamble_decode_outcome`](Self::on_preamble_decode_outcome)
    /// when the connection may leave Wireframe framing after the handshake.
    /// Both methods write the same single success slot, so the last one called
    /// wins.
    ///
    /// # Examples
    ///
    /// ```
    /// use bincode::{Decode, Encode};
    /// use futures::FutureExt;
    /// use wireframe::{app::WireframeApp, server::WireframeServer};
    ///
    /// #[derive(Encode, Decode)]
    /// struct MyPreamble;
    ///
    /// let server = WireframeServer::new(|| -> WireframeApp { WireframeApp::default() })
    ///     .with_preamble::<MyPreamble>()
    ///     .on_preamble_decode_success(|_p: &MyPreamble, _s| async { Ok(()) }.boxed());
    /// ```
    #[must_use]
    pub fn on_preamble_decode_success<H>(mut self, handler: H) -> Self
    where
        H: PreambleSuccessHandler<T>,
    {
        self.on_preamble_success = Some(PreambleSuccessSlot::Legacy(Arc::new(handler)));
        self
    }

    /// Register a handler that chooses what follows a successfully decoded
    /// preamble.
    ///
    /// Unlike [`on_preamble_decode_success`](Self::on_preamble_decode_success),
    /// whose only successful outcome is entering the framed application, this
    /// handler returns a [`PreambleOutcome`]. It can finish the negotiation by
    /// writing through the borrowed [`PreambleWriteView`] and then either
    /// continue into the framed application ([`PreambleOutcome::Framed`]) or
    /// hand the owned stream and the exact unread bytes to application code
    /// ([`PreambleOutcome::Handover`]). The view cannot read, so the callback
    /// cannot consume bytes that belong to the raw phase.
    ///
    /// A hand-over connection never enters `WireframeApp`. It remains counted
    /// as an active connection while the handler future owns it, server
    /// shutdown cancels that future, and the connection is torn down once when
    /// it ends. An error rejects the connection exactly like the legacy
    /// success handler.
    ///
    /// Both success methods write the same slot, so the last one called wins.
    ///
    /// # Examples
    ///
    /// ```
    /// use bincode::{Decode, Encode};
    /// use futures::FutureExt;
    /// use wireframe::{
    ///     app::WireframeApp,
    ///     server::{PreambleOutcome, WireframeServer},
    /// };
    ///
    /// #[derive(Encode, Decode)]
    /// struct MyPreamble;
    ///
    /// let server = WireframeServer::new(|| -> WireframeApp { WireframeApp::default() })
    ///     .with_preamble::<MyPreamble>()
    ///     .on_preamble_decode_outcome(|_p: &MyPreamble, _stream| {
    ///         async move {
    ///             Ok(PreambleOutcome::handover(|stream, unread| {
    ///                 Box::pin(async move {
    ///                     let _ = (stream, unread);
    ///                 })
    ///             }))
    ///         }
    ///         .boxed()
    ///     });
    /// let _ = server;
    /// ```
    #[must_use]
    pub fn on_preamble_decode_outcome<H>(mut self, handler: H) -> Self
    where
        H: OutcomeCallback<T>,
    {
        self.on_preamble_success = Some(PreambleSuccessSlot::Outcome(Arc::new(handler)));
        self
    }

    /// Register a handler invoked when the connection preamble fails to decode.
    ///
    /// The handler receives a [`bincode::error::DecodeError`] and a mutable
    /// [`tokio::net::TcpStream`] so it may emit a response before the
    /// connection is closed. This callback is awaited; if it returns an
    /// error, the error is logged and the connection is closed.
    ///
    /// While a typed decoder pair is installed by
    /// [`with_preamble_decoder`](Self::with_preamble_decoder), this legacy
    /// callback remains dormant regardless of registration order. Calling
    /// [`with_preamble`](Self::with_preamble) clears both callbacks and the pair.
    ///
    /// # Examples
    ///
    /// ```
    /// use futures::FutureExt;
    /// use tokio::io::AsyncWriteExt;
    /// use wireframe::{app::WireframeApp, server::WireframeServer};
    ///
    /// let server = WireframeServer::new(|| -> WireframeApp { WireframeApp::default() })
    ///     .on_preamble_decode_failure(|_err: &bincode::error::DecodeError, stream| {
    ///         async move {
    ///             stream.write_all(b"BAD").await?;
    ///             Ok(())
    ///         }
    ///         .boxed()
    ///     });
    /// ```
    #[must_use]
    pub fn on_preamble_decode_failure<H>(mut self, handler: H) -> Self
    where
        H: FailureCallback,
    {
        self.on_preamble_failure = Some(Arc::new(handler));
        self
    }
}
