//! The inactivity-deadline handle a connection context carries.
//!
//! The handle is armed before the connection's setup runs, so a protocol
//! callback can already clone it or move the deadline. It lives apart from
//! [`super::ConnectionContext`] to keep that module within the size limit.

use crate::inactivity::InactivityHandle;

impl super::ConnectionContext {
    /// Return the handle to this connection's inactivity deadline.
    ///
    /// The handle is present when the application configured a deadline with
    /// [`WireframeApp::inactivity`](crate::app::WireframeApp::inactivity) and
    /// absent otherwise, including for a
    /// [`crate::connection::ConnectionActor`] driven directly. Clone it to
    /// re-arm or disarm the deadline from another task.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use wireframe::hooks::ConnectionContext;
    ///
    /// assert!(ConnectionContext::default().inactivity().is_none());
    /// ```
    #[must_use]
    pub const fn inactivity(&self) -> Option<&InactivityHandle> { self.inactivity.as_ref() }
}
