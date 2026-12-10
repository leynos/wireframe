//! The typed reply handler accepts protocol rejections without an I/O error.

use futures::FutureExt;
use wireframe::{
    client::{PreambleExchangeError, WireframeClientBuilder},
    serializer::BincodeSerializer,
};

fn configure() -> WireframeClientBuilder<BincodeSerializer, u8> {
    WireframeClientBuilder::new()
        .with_preamble(1_u8)
        .on_preamble_reply(|_preamble, _stream| {
            async move {
                Err::<Vec<u8>, _>(PreambleExchangeError::rejected("server status 3"))
            }
            .boxed()
        })
}

fn main() {
    let _ = configure();
}
