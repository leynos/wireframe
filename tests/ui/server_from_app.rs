//! Verifies a pre-built application can construct an unbound server.

use wireframe::{app::WireframeApp, server::WireframeServer};

fn main() {
    let app: WireframeApp = WireframeApp::default();
    let _: WireframeServer<_> = WireframeServer::from_app(app);
}
