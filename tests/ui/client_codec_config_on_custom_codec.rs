//! Verifies that `codec_config` is unavailable on a client that frames with a
//! codec other than `ClientCodecConfig`.

use tokio::net::TcpStream;
use wireframe::{
    client::WireframeClient,
    codec::examples::MysqlFrameCodec,
    rewind_stream::RewindStream,
    serializer::BincodeSerializer,
};

fn inspect(
    client: &WireframeClient<BincodeSerializer, RewindStream<TcpStream>, (), MysqlFrameCodec>,
) {
    let _ = client.codec_config();
}

fn main() { let _ = inspect; }
