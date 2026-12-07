//! Typed registration preserves an explicitly annotated two-parameter server.

use std::{io, sync::Arc};

use futures::future::BoxFuture;
use tokio::{io::AsyncWriteExt, net::TcpStream};
use wireframe::{
    app::WireframeApp,
    preamble::{PreambleRejection, decode_bincode_prefix},
    server::{PreambleRejectionHandler, WireframeServer},
};

#[derive(bincode::Decode)]
struct NonDefaultPreamble {
    tag: u8,
}

#[derive(Debug)]
enum Reason {
    UnsupportedVersion,
}

fn rejected<'a>(rejection: &'a PreambleRejection<Reason>, stream: &'a mut TcpStream) -> BoxFuture<'a, io::Result<()>> {
    Box::pin(async move {
        match rejection {
            PreambleRejection::Rejected(Reason::UnsupportedVersion) => stream.write_all(b"BAD").await,
            _ => Ok(()),
        }
    })
}

fn configured<F>(factory: F) -> WireframeServer<F, NonDefaultPreamble>
where
    F: Fn() -> WireframeApp + Clone + Send + Sync + 'static,
{
    let server: WireframeServer<F, NonDefaultPreamble> = WireframeServer::new(factory)
        .with_preamble::<NonDefaultPreamble>()
        .with_preamble_decoder(
            |bytes: &[u8]| decode_bincode_prefix::<NonDefaultPreamble, Reason>(bytes)
                .try_map(|preamble| if preamble.tag == 1 { Ok(preamble) } else { Err(Reason::UnsupportedVersion) }),
            rejected,
        );
    server
}

fn main() {
    let _: WireframeServer<_, NonDefaultPreamble> = configured(|| -> WireframeApp { WireframeApp::default() });
    let _handler: PreambleRejectionHandler<Reason> = Arc::new(rejected);
}
