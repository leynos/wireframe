//! Server harness for the client unsolicited-push integration tests.

use std::{net::SocketAddr, time::Duration};

use tokio::{sync::oneshot, time::timeout};
use wireframe::{
    app::WireframeApp,
    server::{ServerShutdown, WireframeServer},
};
use wireframe_testing::{TestError, TestResult, unused_listener, wait_for_server_readiness};

/// How long a test waits for a connection-scoped event before failing.
pub(crate) const EVENT_TIMEOUT: Duration = Duration::from_secs(5);

/// Start a server for `app` and wait until it is accepting connections.
pub(crate) async fn spawn_server(app: WireframeApp) -> TestResult<(SocketAddr, ServerShutdown)> {
    let listener = unused_listener()?;
    let server = WireframeServer::from_app(app)
        .workers(1)
        .bind_existing_listener(listener)?;
    let addr = server
        .local_addr()
        .ok_or_else(|| TestError::Msg("server local address missing".into()))?;
    let (ready_tx, ready_rx) = oneshot::channel();
    let shutdown = server.ready_signal(ready_tx).spawn().await?;
    wait_for_server_readiness(ready_rx).await?;
    Ok((addr, shutdown))
}

/// Stop the server and wait for its accept loops to drain.
pub(crate) async fn stop(shutdown: &ServerShutdown) -> TestResult<()> {
    shutdown.stop();
    timeout(EVENT_TIMEOUT, shutdown.drained())
        .await
        .map_err(|_| TestError::Msg("the server did not finish draining".into()))??;
    Ok(())
}
