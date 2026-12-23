//! Reject a server that has already been bound.
//!
//! Only the bind step distinguishes this fixture from a compiling call, so the
//! diagnostic isolates the `Unbound`/`Bound` mismatch.

use wireframe::{app::WireframeApp, server::WireframeServer};
use wireframe_testing::{TestError, spawn_wireframe_server_and_connect};

fn main() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let server = WireframeServer::new(|| -> WireframeApp { WireframeApp::default() })
        .bind_existing_listener(listener)
        .expect("bind the supplied listener");
    let _body =
        async move {
            let _connected = spawn_wireframe_server_and_connect(server, |addr| async move {
                Ok::<_, TestError>(addr)
            })
            .await;
        };
}
