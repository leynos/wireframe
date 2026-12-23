//! Verifies that the pooled client is unavailable once the builder frames
//! with a codec other than `ClientCodecConfig`.

use std::net::SocketAddr;

use wireframe::{
    client::{ClientPoolConfig, WireframeClientBuilder},
    codec::examples::MysqlFrameCodec,
};

async fn connect(addr: SocketAddr) {
    let _ = WireframeClientBuilder::new()
        .with_codec(MysqlFrameCodec::new(4096))
        .connect_pool(addr, ClientPoolConfig::default())
        .await;
}

fn main() { let _ = connect; }
