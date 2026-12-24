//! Verifies `WireframeServer` names exactly three type parameters.

use wireframe::{
    app::WireframeApp,
    server::{Unbound, WireframeServer},
};

fn make_app() -> WireframeApp { WireframeApp::default() }

fn main() {
    let factory: fn() -> WireframeApp = make_app;
    let _: WireframeServer<fn() -> WireframeApp, (), Unbound> = WireframeServer::new(factory);
}
