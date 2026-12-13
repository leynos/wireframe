//! TCP-specific accessors for the client runtime.
//!
//! A client produced by `WireframeClientBuilder::connect` runs over a
//! [`RewindStream`] wrapping a [`TcpStream`]. The accessor here applies only
//! to that transport, whatever frame codec the client uses.
//! Consuming operations that apply to every transport live in the
//! `transport` module.

use tokio::net::TcpStream;

use super::WireframeClient;
use crate::{codec::FrameCodec, rewind_stream::RewindStream, serializer::Serializer};

impl<S, C, F> WireframeClient<S, RewindStream<TcpStream>, C, F>
where
    S: Serializer + Send + Sync,
    C: Send + 'static,
    F: FrameCodec,
{
    /// Access the underlying [`TcpStream`].
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use std::net::SocketAddr;
    ///
    /// use wireframe::client::{ClientError, WireframeClient};
    ///
    /// # #[tokio::main]
    /// # async fn main() -> Result<(), ClientError> {
    /// let addr: SocketAddr = "127.0.0.1:9000".parse().expect("valid socket address");
    /// let client = WireframeClient::builder().connect(addr).await?;
    /// let _stream = client.tcp_stream();
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn tcp_stream(&self) -> &TcpStream { self.framed.get_ref().inner() }
}
