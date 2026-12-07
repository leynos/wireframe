//! Raw connection hand-over after a successful preamble decode.
//!
//! A preamble protocol may negotiate that the connection leaves Wireframe
//! framing altogether: a Hotline sub-version 3 handshake becomes an `HTXF`
//! data stream, a PostgreSQL `CancelRequest` never becomes a session, and a
//! `SOCKS5` reply turns the connection into an opaque relay.
//! [`PreambleOutcome`] lets a setup callback choose that path and hand the
//! owned stream, with the exact bytes already read past the preamble, to
//! application code.

use std::{fmt, io, sync::Arc};

use futures::future::BoxFuture;
use tokio::net::TcpStream;

use super::PreambleHandler;

/// Future returned by a [`RawPhaseHandler`].
pub type RawPhaseFuture = BoxFuture<'static, ()>;

/// Application handler that owns a connection after the preamble.
///
/// The first argument is the owned stream and the second is the exact unread
/// bytes the preamble read buffered. The bytes are delivered once and must be
/// consumed before reading the stream, because they precede anything still
/// waiting in the socket.
///
/// The future runs inside the tracked connection task. The connection stays
/// counted while the future owns the stream; server shutdown cancels the
/// future, which drops the stream and releases the connection. `drained()`
/// therefore resolves only after the future finishes or is cancelled, and the
/// application owes no separate teardown for a connection whose setup never
/// produced a hand-over.
pub type RawPhaseHandler = Box<dyn FnOnce(TcpStream, Vec<u8>) -> RawPhaseFuture + Send + 'static>;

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
    /// counted, cancellable by server shutdown, and torn down once when the
    /// handler future ends.
    Handover(RawPhaseHandler),
}

impl PreambleOutcome {
    /// Build a hand-over outcome from a raw-phase handler.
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
    pub fn handover<H>(handler: H) -> Self
    where
        H: FnOnce(TcpStream, Vec<u8>) -> RawPhaseFuture + Send + 'static,
    {
        Self::Handover(Box::new(handler))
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

/// Handler that decides what follows a successfully decoded preamble.
///
/// The handler receives the decoded preamble and a mutable reference to the
/// stream, so it can finish the negotiation before choosing an outcome. It
/// returns [`PreambleOutcome::Framed`] to enter the framed application or
/// [`PreambleOutcome::Handover`] to transfer ownership. An error rejects the
/// connection exactly like a failing legacy success handler.
pub type PreambleOutcomeHandler<T> = Arc<
    dyn for<'a> Fn(&'a T, &'a mut TcpStream) -> BoxFuture<'a, io::Result<PreambleOutcome>>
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
