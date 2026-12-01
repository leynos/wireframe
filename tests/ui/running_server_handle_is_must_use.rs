//! A discarded `RunningWireframeServer` must be rejected.
//!
//! Dropping the handle requests shutdown, so discarding it silently stops a
//! server the test probably meant to keep. `#[must_use]` forces the caller to
//! bind it or to acknowledge the intent explicitly. The awaited result is
//! propagated, so this case isolates the handle's own attribute rather than
//! the `Result` that always warns when discarded.
#![deny(unused_must_use)]

use wireframe::{app::WireframeApp, server::WireframeServer};
use wireframe_testing::spawn_wireframe_server;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let server = WireframeServer::new(|| -> WireframeApp { WireframeApp::default() });
    spawn_wireframe_server(server).await?;
    Ok(())
}
