//! Pooled connection establishment for `WireframeClientBuilder`.

use std::net::SocketAddr;

use bincode::Encode;

use super::WireframeClientBuilder;
use crate::{
    client::{
        ClientCodecConfig,
        ClientError,
        pool::{ClientPoolConfig, WireframeClientPool},
    },
    serializer::Serializer,
};

impl<S, P, C> WireframeClientBuilder<S, P, C, ClientCodecConfig, tokio::net::TcpStream>
where
    S: Serializer + Clone + Send + Sync + 'static,
    P: Encode + Clone + Send + Sync + 'static,
    C: Send + 'static,
{
    /// Establish a pooled client with warm reusable sockets.
    ///
    /// Each slot in the returned pool preserves preamble state until `bb8`
    /// recycles the idle socket. The pool always dials TCP, so the builder
    /// must still be in its default `TcpStream` state.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError`] if the pool cannot be built. Sockets open lazily
    /// on first use, so an unreachable server is reported by the first
    /// operation on a lease rather than here.
    pub async fn connect_pool(
        self,
        addr: SocketAddr,
        pool_config: ClientPoolConfig,
    ) -> Result<WireframeClientPool<S, P, C>, ClientError> {
        WireframeClientPool::connect(addr, pool_config, self.into_parts()).await
    }
}
