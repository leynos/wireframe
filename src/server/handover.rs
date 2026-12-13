//! Raw connection hand-over after a successful preamble decode.
//!
//! A preamble protocol may negotiate that the connection leaves Wireframe
//! framing altogether: a Hotline sub-version 3 handshake becomes an `HTXF`
//! data stream, a PostgreSQL `CancelRequest` never becomes a session, and a
//! `SOCKS5` reply turns the connection into an opaque relay.
//! [`PreambleOutcome`] lets a setup callback choose that path and hand the
//! owned stream, with the exact bytes already read past the preamble, to
//! application code.

use std::{
    fmt,
    io,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

use futures::future::BoxFuture;
use tokio::{io::AsyncWrite, net::TcpStream};

use super::PreambleHandler;

/// Future returned by a [`RawPhaseHandler`].
pub type RawPhaseFuture = BoxFuture<'static, ()>;

/// Future returned by a [`RawPhaseTeardown`].
pub type RawPhaseTeardownFuture = BoxFuture<'static, ()>;

/// Application handler that owns a connection after the preamble.
///
/// The first argument is the owned stream and the second is the exact unread
/// bytes the preamble read buffered. The bytes are delivered once and must be
/// consumed before reading the stream, because they precede anything still
/// waiting in the socket.
///
/// The future runs inside the tracked connection task. The connection stays
/// counted while the future owns the stream; server shutdown cancels the
/// future, which drops the stream. The separate [`RawConnectionHandoff`]
/// teardown is awaited afterwards, so `drained()` resolves only after both the
/// raw phase and its teardown have finished.
pub type RawPhaseHandler = Box<dyn FnOnce(TcpStream, Vec<u8>) -> RawPhaseFuture + Send + 'static>;

/// One-shot teardown awaited after a raw phase releases its transport.
///
/// It runs after the runner future ends, fails, panics, or is cancelled by
/// server shutdown. By then the runner and its stream have been dropped, so
/// the teardown may wait for the peer to observe closure. `drained()` includes
/// this future, and the active-connection guard stays held until it finishes.
pub type RawPhaseTeardown = Box<dyn FnOnce() -> RawPhaseTeardownFuture + Send + 'static>;

/// The runner and one-shot teardown selected by a hand-over outcome.
///
/// [`PreambleOutcome::handover`] supplies a no-op teardown. Use
/// [`PreambleOutcome::handover_with_teardown`] when resources must be released
/// after the transport has been dropped.
pub struct RawConnectionHandoff {
    /// Application future that owns the stream.
    runner: RawPhaseHandler,
    /// Future awaited after the runner ends or is cancelled.
    teardown: RawPhaseTeardown,
}

impl RawConnectionHandoff {
    /// Pair a raw-phase runner with its teardown.
    #[must_use]
    pub fn new(runner: RawPhaseHandler, teardown: RawPhaseTeardown) -> Self {
        Self { runner, teardown }
    }

    /// Take the runner and teardown out of the hand-off.
    pub(crate) fn into_parts(self) -> (RawPhaseHandler, RawPhaseTeardown) {
        (self.runner, self.teardown)
    }
}

impl fmt::Debug for RawConnectionHandoff {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RawConnectionHandoff(..)")
    }
}

/// No-op teardown used by [`PreambleOutcome::handover`].
fn no_teardown() -> RawPhaseTeardownFuture { Box::pin(async {}) }

/// What happens after the preamble decodes successfully.
#[derive(Default)]
#[non_exhaustive]
pub enum PreambleOutcome {
    /// Continue into the framed Wireframe application.
    ///
    /// This is the default and matches a legacy success handler returning
    /// `Ok(())`. The connection's unread bytes are replayed to the codec.
    #[default]
    Framed,
    /// Hand the raw stream and its unread bytes to application code.
    ///
    /// The connection no longer enters the framed application. It stays
    /// counted, cancellable by server shutdown, and its separate teardown is
    /// awaited once after the runner future ends or is cancelled.
    Handover(RawConnectionHandoff),
}

impl PreambleOutcome {
    /// Build a hand-over outcome with a no-op teardown.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::server::PreambleOutcome;
    ///
    /// let outcome = PreambleOutcome::handover(|_stream, _unread| Box::pin(async {}));
    /// assert!(matches!(outcome, PreambleOutcome::Handover(_)));
    /// ```
    #[must_use]
    pub fn handover<H>(runner: H) -> Self
    where
        H: FnOnce(TcpStream, Vec<u8>) -> RawPhaseFuture + Send + 'static,
    {
        Self::Handover(RawConnectionHandoff::new(
            Box::new(runner),
            Box::new(no_teardown),
        ))
    }

    /// Build a hand-over outcome with a separate awaited teardown.
    ///
    /// The teardown runs after the runner future finishes or is cancelled,
    /// once the transport has been dropped, and `drained()` waits for it.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::server::PreambleOutcome;
    ///
    /// let outcome = PreambleOutcome::handover_with_teardown(
    ///     |_stream, _unread| Box::pin(async {}),
    ///     || Box::pin(async {}),
    /// );
    /// assert!(matches!(outcome, PreambleOutcome::Handover(_)));
    /// ```
    #[must_use]
    pub fn handover_with_teardown<H, T>(runner: H, teardown: T) -> Self
    where
        H: FnOnce(TcpStream, Vec<u8>) -> RawPhaseFuture + Send + 'static,
        T: FnOnce() -> RawPhaseTeardownFuture + Send + 'static,
    {
        Self::Handover(RawConnectionHandoff::new(
            Box::new(runner),
            Box::new(teardown),
        ))
    }
}

impl fmt::Debug for PreambleOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Framed => f.write_str("PreambleOutcome::Framed"),
            Self::Handover(_) => f.write_str("PreambleOutcome::Handover(..)"),
        }
    }
}

/// Write-only view of the connection offered to an outcome callback.
///
/// The callback may finish the handshake by writing a reply, but it cannot
/// read from the socket. Bytes coalesced with the preamble therefore stay
/// available to the raw-phase runner: the unread prefix is replayed first and
/// the rest follows in the socket. The view borrows the stream only for the
/// callback's future, and ownership passes to the runner or back to framing
/// once the outcome returns.
pub struct PreambleWriteView<'a> {
    /// The connection the callback may write its reply to.
    stream: &'a mut TcpStream,
}

impl<'a> PreambleWriteView<'a> {
    /// Borrow `stream` as a write-only view.
    pub(crate) const fn new(stream: &'a mut TcpStream) -> Self { Self { stream } }
}

impl AsyncWrite for PreambleWriteView<'_> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        Pin::new(&mut *this.stream).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        Pin::new(&mut *this.stream).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        Pin::new(&mut *this.stream).poll_shutdown(cx)
    }
}

/// Handler that decides what follows a successfully decoded preamble.
///
/// The handler receives the decoded preamble and a write-only view of the
/// connection, so it can finish the negotiation before choosing an outcome. It
/// returns [`PreambleOutcome::Framed`] to enter the framed application or
/// [`PreambleOutcome::Handover`] to transfer ownership. An error rejects the
/// connection exactly like a failing legacy success handler.
pub type PreambleOutcomeHandler<T> = Arc<
    dyn for<'a> Fn(
            &'a T,
            &'a mut PreambleWriteView<'a>,
        ) -> BoxFuture<'a, io::Result<PreambleOutcome>>
        + Send
        + Sync
        + 'static,
>;

/// The single success slot, holding either callback form.
///
/// The server registers one success callback per preamble type. Keeping both
/// forms in one slot preserves the existing last-registration-wins behaviour
/// without duplicating the handshake path.
pub(crate) enum PreambleSuccessSlot<T> {
    /// Legacy callback: `Ok(())` proceeds to framing, an error rejects.
    Legacy(PreambleHandler<T>),
    /// Outcome callback: chooses framing, hand-over, or rejection.
    Outcome(PreambleOutcomeHandler<T>),
}

impl<T> Clone for PreambleSuccessSlot<T> {
    fn clone(&self) -> Self {
        match self {
            Self::Legacy(handler) => Self::Legacy(Arc::clone(handler)),
            Self::Outcome(handler) => Self::Outcome(Arc::clone(handler)),
        }
    }
}

impl<T> fmt::Debug for PreambleSuccessSlot<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Legacy(_) => f.write_str("Legacy(<handler>)"),
            Self::Outcome(_) => f.write_str("Outcome(<handler>)"),
        }
    }
}
