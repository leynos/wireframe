//! The connection-scoped view lent to handlers, middleware, and setup.
//!
//! A prepared application is shared by every connection, so nothing captured
//! by a route closure can belong to one connection. [`ConnectionView`] is how
//! the runtime tells a handler which connection it is serving: it carries the
//! [`ConnectionId`], the peer address, and a typed borrow of the value that
//! [`WireframeApp::on_connection_setup`] produced for that connection.
//!
//! The view borrows; it never owns. The connection runtime keeps the setup
//! value for the whole connection and hands it by value to teardown once
//! processing has stopped, so the lifetime `'conn` is what guarantees no
//! handler can still hold the state when teardown receives it. See
//! [ADR 028](https://github.com/leynos/wireframe/blob/main/docs/adrs/adr-0028-lend-connection-identity-and-state-to-handlers.md).
//!
//! [`WireframeApp::on_connection_setup`]: crate::app::WireframeApp::on_connection_setup

use std::{any::Any, fmt, net::SocketAddr};

use crate::session::ConnectionId;

/// Type-erased borrow of a connection's setup value.
///
/// The bounds are what let the borrow cross an `await` inside a `Send`
/// handler future.
pub(crate) type LentState<'conn> = &'conn (dyn Any + Send + Sync);

/// Borrow a typed setup value as a [`LentState`].
///
/// Stored as a plain function pointer beside the setup callback, so the `Sync`
/// requirement is paid once, where the state type is named, instead of on
/// every `C` bound in the crate.
pub(crate) type StateLender<C> = for<'conn> fn(&'conn C) -> LentState<'conn>;

/// A borrowed view of the connection a handler is serving.
///
/// Route handlers, streaming handlers, and connection setup receive the view
/// as an argument; middleware reads it from
/// [`ServiceRequest::connection`](crate::middleware::ServiceRequest::connection).
/// The view is `Copy`, so pass it by value.
///
/// The state it lends is shared (`&T`), because a streaming handler and the
/// requests parked behind it can be live on one connection at once. Give the
/// state interior mutability (atomics, a `Mutex`, or a channel) when handlers
/// must change it, and store an `Arc` inside it when a spawned task needs to
/// keep part of it beyond the handler call.
///
/// # Examples
///
/// ```rust
/// use std::sync::atomic::{AtomicU32, Ordering};
///
/// use wireframe::{app::ConnectionView, session::ConnectionId};
///
/// struct Session {
///     requests: AtomicU32,
/// }
///
/// let session = Session {
///     requests: AtomicU32::new(0),
/// };
/// let view = ConnectionView::detached()
///     .with_connection_id(ConnectionId::new(7))
///     .with_state(&session);
///
/// let lent = view.state::<Session>().expect("the view lends a Session");
/// lent.requests.fetch_add(1, Ordering::Relaxed);
///
/// assert_eq!(view.connection_id(), Some(ConnectionId::new(7)));
/// assert_eq!(session.requests.load(Ordering::Relaxed), 1);
/// assert!(view.state::<String>().is_none());
/// ```
#[derive(Clone, Copy, Default)]
pub struct ConnectionView<'conn> {
    /// Identifier the connection published under, absent when detached.
    connection_id: Option<ConnectionId>,
    /// Peer address of the accepted socket, absent when it is not reported.
    peer_addr: Option<SocketAddr>,
    /// Setup value lent for the connection's lifetime, absent without setup.
    state: Option<LentState<'conn>>,
}

impl ConnectionView<'static> {
    /// Create a view that belongs to no connection.
    ///
    /// This is what a service sees when it is called directly, outside a
    /// connection, and the starting point for building a view in a unit test.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use wireframe::app::ConnectionView;
    ///
    /// let view = ConnectionView::detached();
    /// assert_eq!(view.connection_id(), None);
    /// assert_eq!(view.peer_addr(), None);
    /// assert!(view.state::<()>().is_none());
    /// ```
    #[must_use]
    pub const fn detached() -> Self {
        Self {
            connection_id: None,
            peer_addr: None,
            state: None,
        }
    }
}

impl<'conn> ConnectionView<'conn> {
    /// Return a copy of this view that reports `connection_id`.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use wireframe::{app::ConnectionView, session::ConnectionId};
    ///
    /// let view = ConnectionView::detached().with_connection_id(ConnectionId::new(3));
    /// assert_eq!(view.connection_id(), Some(ConnectionId::new(3)));
    /// ```
    #[must_use]
    pub const fn with_connection_id(mut self, connection_id: ConnectionId) -> Self {
        self.connection_id = Some(connection_id);
        self
    }

    /// Return a copy of this view that reports `peer_addr`.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use std::net::SocketAddr;
    ///
    /// use wireframe::app::ConnectionView;
    ///
    /// let peer = SocketAddr::from(([127, 0, 0, 1], 4000));
    /// let view = ConnectionView::detached().with_peer_addr(Some(peer));
    /// assert_eq!(view.peer_addr(), Some(peer));
    /// ```
    #[must_use]
    pub const fn with_peer_addr(mut self, peer_addr: Option<SocketAddr>) -> Self {
        self.peer_addr = peer_addr;
        self
    }

    /// Return a copy of this view that lends `state`.
    ///
    /// The returned view cannot outlive `state`, which is how a unit test
    /// reproduces the lending the connection runtime performs.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use wireframe::app::ConnectionView;
    ///
    /// let greeting = String::from("hello");
    /// let view = ConnectionView::detached().with_state(&greeting);
    /// assert_eq!(view.state::<String>().map(String::as_str), Some("hello"));
    /// ```
    #[must_use]
    pub fn with_state<T>(self, state: &T) -> ConnectionView<'_>
    where
        T: Any + Send + Sync,
    {
        self.with_lent_state(Some(state))
    }

    /// Return a copy of this view that lends an already erased state borrow.
    pub(crate) const fn with_lent_state(self, state: Option<LentState<'_>>) -> ConnectionView<'_> {
        ConnectionView {
            connection_id: self.connection_id,
            peer_addr: self.peer_addr,
            state,
        }
    }

    /// Return the identifier of the connection being served.
    ///
    /// The identifier is present on every connection the runtime drives, and
    /// absent on a [detached](ConnectionView::detached) view. It is the key
    /// under which the connection's push handle is published in the
    /// [`SessionRegistry`](crate::session::SessionRegistry).
    ///
    /// # Examples
    ///
    /// ```rust
    /// use wireframe::app::ConnectionView;
    ///
    /// assert_eq!(ConnectionView::detached().connection_id(), None);
    /// ```
    #[must_use]
    pub const fn connection_id(&self) -> Option<ConnectionId> { self.connection_id }

    /// Return the peer address of the accepted socket, when it is known.
    ///
    /// The address is present for connections accepted by
    /// [`WireframeServer`](crate::server::WireframeServer) and absent for a
    /// connection driven over a stream that has no peer, such as an in-memory
    /// duplex.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use wireframe::app::ConnectionView;
    ///
    /// assert_eq!(ConnectionView::detached().peer_addr(), None);
    /// ```
    #[must_use]
    pub const fn peer_addr(&self) -> Option<SocketAddr> { self.peer_addr }

    /// Borrow the connection's setup value as a `T`.
    ///
    /// Returns `None` when the application registered no setup callback, when
    /// the callback's value is not a `T`, and during setup itself, because the
    /// value does not exist yet. The borrow lasts for the connection, not just
    /// for this view, so it may be held across an `await`.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use wireframe::app::ConnectionView;
    ///
    /// let limit = 16_u32;
    /// let view = ConnectionView::detached().with_state(&limit);
    ///
    /// assert_eq!(view.state::<u32>(), Some(&16));
    /// assert_eq!(view.state::<u64>(), None);
    /// ```
    #[must_use]
    pub fn state<T: Any>(&self) -> Option<&'conn T> {
        let state: &'conn dyn Any = self.state?;
        state.downcast_ref()
    }
}

impl fmt::Debug for ConnectionView<'_> {
    /// Report the identity and whether state is lent, never the state itself.
    ///
    /// The setup value is an opaque application type that may hold secrets, so
    /// it must not reach a log through a derived `Debug`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectionView")
            .field("connection_id", &self.connection_id)
            .field("peer_addr", &self.peer_addr)
            .field("has_state", &self.state.is_some())
            .finish()
    }
}

#[cfg(test)]
#[path = "connection_view_tests.rs"]
mod tests;
