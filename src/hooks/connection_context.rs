//! The per-connection context protocol callbacks observe.
//!
//! [`ConnectionContext`] is built by the connection's accept side and read by
//! every protocol callback on that connection. It lives apart from
//! [`super`] so that module stays within the size limit.

use std::{any::Any, net::SocketAddr};

use super::{ConnectionOrigin, DecodedPreamble};
use crate::{inactivity::InactivityHandle, session::ConnectionId};

/// Per-connection state passed to protocol callbacks.
///
/// The context is intentionally extensible. Future protocol features may
/// require storing connection-local data without breaking existing APIs, so the
/// struct is non-exhaustive and obtains the connection identifier from the
/// server rather than from a public constructor.
#[derive(Clone, Default)]
#[non_exhaustive]
pub struct ConnectionContext {
    /// Identifier assigned by the server, absent for standalone actors.
    connection_id: Option<ConnectionId>,
    /// Peer address of the accepted socket, absent when it is not reported.
    peer_addr: Option<SocketAddr>,
    /// Preamble the server decoded and accepted, absent without a handshake.
    preamble: Option<DecodedPreamble>,
    /// Handle to this connection's inactivity deadline, when one is configured.
    pub(super) inactivity: Option<InactivityHandle>,
}

impl ConnectionContext {
    /// Attach the identifier the connection claimed when it published.
    ///
    /// The identifier is decided at publication, so a context built before the
    /// connection registers cannot carry one.
    pub(crate) const fn with_published_id(mut self, connection_id: ConnectionId) -> Self {
        self.connection_id = Some(connection_id);
        self
    }

    /// Build the context for a connection from what its accept side reported.
    ///
    /// Only a preamble the success callback accepted reaches an origin, so a
    /// rejected or failed handshake never leaves a value in a context.
    pub(crate) fn from_origin(origin: ConnectionOrigin) -> Self {
        Self {
            connection_id: None,
            peer_addr: origin.peer_addr,
            preamble: origin.preamble,
            inactivity: None,
        }
    }

    /// Attach the handle to this connection's inactivity deadline.
    ///
    /// The deadline is armed before setup runs, so the setup callback can
    /// already clone the handle or re-arm through it.
    pub(crate) fn with_inactivity(mut self, inactivity: Option<InactivityHandle>) -> Self {
        self.inactivity = inactivity;
        self
    }

    /// Return the identifier of the connection this context belongs to.
    ///
    /// The identifier is present for connections accepted by
    /// [`crate::server::WireframeServer`] and absent for a
    /// [`crate::connection::ConnectionActor`] driven directly by an
    /// application or test.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use wireframe::hooks::ConnectionContext;
    ///
    /// assert_eq!(ConnectionContext::default().connection_id(), None);
    /// ```
    #[must_use]
    pub const fn connection_id(&self) -> Option<ConnectionId> { self.connection_id }

    /// Return the peer address of the accepted socket, when it is known.
    ///
    /// The address is present for connections accepted by
    /// [`crate::server::WireframeServer`] and absent for standalone actors or
    /// transports without a peer, so it can label connection diagnostics.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use wireframe::hooks::ConnectionContext;
    ///
    /// assert_eq!(ConnectionContext::default().peer_addr(), None);
    /// ```
    #[must_use]
    pub const fn peer_addr(&self) -> Option<SocketAddr> { self.peer_addr }

    /// Return the preamble this connection's handshake decoded, as `P`.
    ///
    /// [`crate::server::WireframeServer`] decodes the preamble type chosen
    /// with [`with_preamble`](crate::server::WireframeServer::with_preamble),
    /// offers it to the success callback, and then keeps it for the
    /// connection that follows. A protocol whose opening exchange selects
    /// per-connection behaviour reads it here instead of passing it through
    /// global or task-local state. Wireframe does not interpret the value.
    ///
    /// The result is `None` when `P` is not the server's preamble type, and
    /// for a connection that was not accepted by a server: a standalone
    /// [`crate::connection::ConnectionActor`], or a stream handed directly to
    /// [`crate::app::PreparedApp::handle_connection_result`]. A connection
    /// whose preamble failed to decode, or whose success callback rejected
    /// it, never reaches the application, so no context observes its value.
    ///
    /// The preamble is dropped when the connection ends. A clone of the
    /// context shares it, so a hook that keeps a clone keeps the preamble
    /// alive until the last clone is dropped.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use wireframe::hooks::{ConnectionContext, WireframeProtocol};
    ///
    /// #[derive(bincode::Decode)]
    /// struct Hello {
    ///     sub_version: u16,
    /// }
    ///
    /// struct VersionedProtocol;
    ///
    /// impl WireframeProtocol for VersionedProtocol {
    ///     type Frame = Vec<u8>;
    ///     type ProtocolError = ();
    ///
    ///     fn before_send(&self, frame: &mut Vec<u8>, ctx: &mut ConnectionContext) {
    ///         // Branch on what this connection's own handshake negotiated.
    ///         if ctx
    ///             .preamble::<Hello>()
    ///             .is_some_and(|hello| hello.sub_version >= 2)
    ///         {
    ///             frame.push(0xff);
    ///         }
    ///     }
    /// }
    ///
    /// // Outside a server connection there is no preamble to report.
    /// assert!(ConnectionContext::default().preamble::<Hello>().is_none());
    /// ```
    #[must_use]
    pub fn preamble<P: Any>(&self) -> Option<&P> {
        self.preamble
            .as_ref()
            .and_then(DecodedPreamble::downcast_ref)
    }
}
