//! The legacy preamble success handler keeps its `io::Result` contract.

use std::io;

use futures::FutureExt;
use wireframe::{
    client::WireframeClientBuilder,
    serializer::BincodeSerializer,
};

fn configure() -> WireframeClientBuilder<BincodeSerializer, u8> {
    WireframeClientBuilder::new()
        .with_preamble(1_u8)
        .on_preamble_success(|_preamble, _stream| {
            async move { Ok::<Vec<u8>, io::Error>(Vec::new()) }.boxed()
        })
}

fn main() {
    let _ = configure();
}
