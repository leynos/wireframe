//! Legacy callbacks retain the two-parameter server type without preamble defaults.

use std::io;

use bincode::error::DecodeError;
use futures::future::BoxFuture;
use tokio::{io::AsyncWriteExt, net::TcpStream};
use wireframe::{app::WireframeApp, server::WireframeServer};

#[derive(bincode::Decode)]
struct NonDefaultPreamble {
    tag: u8,
}

fn success<'a>(preamble: &'a NonDefaultPreamble, stream: &'a mut TcpStream) -> BoxFuture<'a, io::Result<()>> {
    Box::pin(async move { stream.write_all(&[preamble.tag]).await })
}

fn failure<'a>(_error: &'a DecodeError, _stream: &'a mut TcpStream) -> BoxFuture<'a, io::Result<()>> {
    Box::pin(async { Ok(()) })
}

fn configured<F>(factory: F) -> WireframeServer<F, NonDefaultPreamble>
where
    F: Fn() -> WireframeApp + Clone + Send + Sync + 'static,
{
    let server: WireframeServer<F, NonDefaultPreamble> = WireframeServer::new(factory)
        .with_preamble::<NonDefaultPreamble>()
        .on_preamble_decode_success(success)
        .on_preamble_decode_failure(failure);
    server
}

fn main() {
    let _: WireframeServer<_, NonDefaultPreamble> = configured(|| -> WireframeApp { WireframeApp::default() });
}
