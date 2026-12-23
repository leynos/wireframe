//! Verifies that the pooled client is unavailable once a supplied stream is
//! selected; pooling needs a TCP stream the pool can dial.

use std::net::SocketAddr;

use tokio::io::DuplexStream;
use wireframe::client::{ClientPoolConfig, WireframeClientBuilder};

async fn connect(addr: SocketAddr) {
    let _ = WireframeClientBuilder::new()
        .for_stream::<DuplexStream>()
        .connect_pool(addr, ClientPoolConfig::default())
        .await;
}

fn main() { let _ = connect; }