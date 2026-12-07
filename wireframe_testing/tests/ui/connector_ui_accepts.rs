//! Compile-time case that must succeed for the connector UI harness.
//!
//! This `trybuild` pass fixture proves that
//! `spawn_wireframe_server_and_connect` accepts a connector whose client is
//! borrowed, non-`Clone` and non-`Send`, and that the retained pair helpers
//! still infer `WireframePair`. `connector_ui_rejects_bound.rs` is its failing
//! counterpart, which checks that an already-bound server is rejected at the
//! typestate boundary. Both cases run through
//! `wireframe_testing/tests/connector_ui.rs`.

use std::{future, net::SocketAddr, rc::Rc};

use wireframe::{app::WireframeApp, server::WireframeServer};
use wireframe_testing::{
    RunningWireframeServer, TestError, WireframePair, spawn_wireframe_pair,
    spawn_wireframe_pair_default, spawn_wireframe_server_and_connect,
};

/// Client that borrows a name and shares an `Rc`.
///
/// It is deliberately neither `'static`, `Send`, nor `Clone`.
struct BorrowingClient<'a> {
    /// Borrowed name the connector keeps.
    name: &'a str,
    /// Shared value that keeps the client non-`Send` and non-`Clone`.
    shared: Rc<u8>,
}

/// Accept only the exact transferred client and handle.
fn accept_transfer<'a>(
    transferred: (RunningWireframeServer, BorrowingClient<'a>),
) -> (RunningWireframeServer, BorrowingClient<'a>) {
    let BorrowingClient { name, shared } = &transferred.1;
    debug_assert_eq!(*name, "borrowed", "the client keeps the borrowed name");
    debug_assert_eq!(**shared, 7, "the client keeps the shared value");
    transferred
}

/// Accept only a [`WireframePair`], pinning the retained helpers' inference.
fn accept_pair(pair: WireframePair) -> WireframePair {
    pair
}

fn main() {
    let _body = async {
        let borrowed = String::from("borrowed");
        let borrowed_name: &str = &borrowed;
        let server = WireframeServer::new(|| -> WireframeApp { WireframeApp::default() });
        let move_only = Rc::new(7_u8);
        let connector = move |addr: SocketAddr| async move {
            let held = move_only;
            let _ = addr;
            future::ready(()).await;
            Ok::<_, TestError>(BorrowingClient {
                name: borrowed_name,
                shared: held,
            })
        };
        let transferred = spawn_wireframe_server_and_connect(server, connector).await;
        if let Ok(transferred) = transferred {
            drop(accept_transfer(transferred));
        }

        let pair =
            spawn_wireframe_pair_default(|| -> WireframeApp { WireframeApp::default() }).await;
        if let Ok(pair) = pair {
            drop(accept_pair(pair));
        }
        let pair = spawn_wireframe_pair(
            || -> WireframeApp { WireframeApp::default() },
            |builder| builder,
        )
        .await;
        if let Ok(pair) = pair {
            drop(accept_pair(pair));
        }
    };
}
