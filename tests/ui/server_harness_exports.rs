//! Pin the harness's exported surface and its option accessors.
//!
//! This case compiles and runs a real harness lifecycle from outside the
//! crate, so a removed export, a changed builder signature, or a getter that
//! stops reporting the configured bound fails at the API boundary.
use std::time::Duration;

use wireframe::{app::WireframeApp, server::WireframeServer};
// The two other entry points are imported so their exports stay pinned; the
// crate's own tests exercise them, and naming them here as values would need
// generic arguments they cannot infer.
#[allow(unused_imports)]
use wireframe_testing::{
    RunningWireframeServer, ServerHarnessOptions, ShutdownOutcome, spawn_wireframe_server,
    spawn_wireframe_server_on, spawn_wireframe_server_with_options,
};

fn assert_auto_traits<T: Send + Sync + Unpin>() {}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    assert_auto_traits::<RunningWireframeServer>();

    let options = ServerHarnessOptions::default()
        .with_readiness_timeout(Some(Duration::from_secs(1)))
        .with_shutdown_timeout(None);
    assert_eq!(options.readiness_timeout(), Some(Duration::from_secs(1)));
    assert_eq!(options.shutdown_timeout(), None);

    let server = WireframeServer::new(|| -> WireframeApp { WireframeApp::default() }).workers(1);
    let mut running = spawn_wireframe_server(server).await?;
    assert!(running.local_addr().ip().is_loopback());
    running.shutdown().await?;
    assert_eq!(running.shutdown_outcome(), Some(ShutdownOutcome::Completed));
    Ok(())
}