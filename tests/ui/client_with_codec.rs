//! Verifies that a client can be built with the server's frame codec, and
//! that the default builder keeps its three-parameter type.

use std::net::SocketAddr;

use tokio::net::TcpStream;
use wireframe::{
    client::{ClientCodecConfig, ClientError, WireframeClient, WireframeClientBuilder},
    codec::{FrameCodec, examples::MysqlFrameCodec},
    rewind_stream::RewindStream,
    serializer::BincodeSerializer,
};

/// Client type produced by `connect` after `with_codec(MysqlFrameCodec)`.
type MysqlClient =
    WireframeClient<BincodeSerializer, RewindStream<TcpStream>, (), MysqlFrameCodec>;

/// The codec becomes the client's fourth type parameter.
async fn connect_with_mysql_codec(addr: SocketAddr) -> Result<MysqlClient, ClientError> {
    WireframeClient::builder()
        .with_codec(MysqlFrameCodec::new(4096))
        .connect(addr)
        .await
}

/// `codec` returns the installed codec's own type.
fn installed_limit(client: &MysqlClient) -> usize { client.codec().max_frame_length() }

/// Omitting the codec parameter still names the default builder.
fn default_builder() -> WireframeClientBuilder<BincodeSerializer, (), ()> {
    WireframeClientBuilder::new()
}

/// Passing the default codec to `with_codec` keeps the length-prefix setters.
fn explicit_default_codec() -> WireframeClientBuilder {
    WireframeClientBuilder::new()
        .with_codec(ClientCodecConfig::default())
        .max_frame_length(2048)
}

fn main() {
    let _ = connect_with_mysql_codec;
    let _ = installed_limit;
    let _ = default_builder();
    let _ = explicit_default_codec();
}
