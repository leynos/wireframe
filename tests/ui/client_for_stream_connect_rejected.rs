//! Verifies that `connect(addr)` is unavailable once a supplied stream is
//! selected; the caller must use `connect_with`.

use std::net::SocketAddr;

use tokio::io::DuplexStream;
use wireframe::client::WireframeClientBuilder;

async fn connect(addr: SocketAddr) {
    let _ = WireframeClientBuilder::new()
        .for_stream::<DuplexStream>()
        .connect(addr)
        .await;
}

fn main() { let _ = connect; }