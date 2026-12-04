//! Accessors for client connection state.
//!
//! The state is produced by `on_connection_setup` and consumed by the
//! teardown hook. Keeping the accessors beside the runtime would push that
//! module past the repository's size limit, so they live here as another
//! inherent implementation.

use super::{WireframeClient, runtime::ClientStream};
use crate::codec::FrameCodec;

impl<S, T, C, F> WireframeClient<S, T, C, F>
where
    T: ClientStream,
    F: FrameCodec,
{
    /// Borrow the connection state produced by `on_connection_setup`.
    ///
    /// Returns `None` when the builder has no setup handler. Contextual
    /// request hooks receive the same state through their context.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use std::net::SocketAddr;
    ///
    /// use wireframe::client::{ClientError, WireframeClient};
    ///
    /// struct Session {
    ///     requests: u64,
    /// }
    ///
    /// # #[tokio::main]
    /// # async fn main() -> Result<(), ClientError> {
    /// let addr: SocketAddr = "127.0.0.1:9000".parse().expect("valid socket address");
    /// let client = WireframeClient::builder()
    ///     .on_connection_setup(|| async { Session { requests: 0 } })
    ///     .connect(addr)
    ///     .await?;
    /// assert_eq!(
    ///     client.connection_state().map(|state| state.requests),
    ///     Some(0)
    /// );
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub const fn connection_state(&self) -> Option<&C> { self.connection_state.as_ref() }

    /// Mutably borrow the connection state produced by `on_connection_setup`.
    ///
    /// Returns `None` when the builder has no setup handler.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use std::net::SocketAddr;
    ///
    /// use wireframe::client::{ClientError, WireframeClient};
    ///
    /// struct Session {
    ///     requests: u64,
    /// }
    ///
    /// # #[tokio::main]
    /// # async fn main() -> Result<(), ClientError> {
    /// let addr: SocketAddr = "127.0.0.1:9000".parse().expect("valid socket address");
    /// let mut client = WireframeClient::builder()
    ///     .on_connection_setup(|| async { Session { requests: 0 } })
    ///     .connect(addr)
    ///     .await?;
    /// if let Some(state) = client.connection_state_mut() {
    ///     state.requests += 1;
    /// }
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub const fn connection_state_mut(&mut self) -> Option<&mut C> {
        self.connection_state.as_mut()
    }
}
