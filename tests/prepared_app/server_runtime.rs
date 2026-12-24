//! Guarded server startup helpers for the prepared-application tests.

use std::time::Duration;

use tokio::{io::AsyncWriteExt, net::TcpStream, sync::oneshot};
use wireframe::{
    server::{ServerError, WireframeServer},
    test_helpers::{JoinOutcome, ServerTaskGuard},
};
use wireframe_testing::{
    TestError,
    TestResult,
    unused_listener,
    wait_for_listener_release,
    wait_for_server_readiness,
};

use super::{
    CONNECTIONS,
    ConnectionStartupCounts,
    ConnectionStartupInstrumentation,
    TestApp,
    build_frame,
    wait_for_counts,
};

/// A running test server: its address, shutdown trigger and supervisor task.
struct RunningServer {
    address: std::net::SocketAddr,
    shutdown_tx: oneshot::Sender<()>,
    task: ServerTaskGuard<Result<(), ServerError>>,
}

/// Starts a single-worker server and waits until it reports readiness.
async fn start_ready_server(
    app_factory: impl Fn() -> TestResult<TestApp> + Clone + Send + Sync + 'static,
) -> TestResult<RunningServer> {
    let server = WireframeServer::new(app_factory)
        .workers(1)
        .bind_existing_listener(unused_listener()?)?;
    let address = server
        .local_addr()
        .ok_or_else(|| "server did not report a bound address".to_owned())?;
    let (ready_tx, ready_rx) = oneshot::channel();
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let server_task = ServerTaskGuard::new(tokio::spawn(async move {
        server
            .ready_signal(ready_tx)
            .run_with_shutdown(async {
                drop(shutdown_rx.await);
            })
            .await
    }));

    if let Err(error) = wait_for_server_readiness(ready_rx).await {
        let _cleanup = server_task.abort_and_join().await;
        return Err(error);
    }
    Ok(RunningServer {
        address,
        shutdown_tx,
        task: server_task,
    })
}

/// Opens the test connections and sends each one a startup frame.
async fn open_startup_connections(address: std::net::SocketAddr) -> TestResult<Vec<TcpStream>> {
    let frame = build_frame(1, Vec::new())?;
    let mut connections = Vec::with_capacity(CONNECTIONS);
    for _ in 0..CONNECTIONS {
        let mut connection = TcpStream::connect(address).await?;
        connection.write_all(&frame).await?;
        connections.push(connection);
    }
    Ok(connections)
}

/// Runs server connections and waits for their startup instrumentation.
pub(super) async fn run_server_connections(
    app_factory: impl Fn() -> TestResult<TestApp> + Clone + Send + Sync + 'static,
    instrumentation: &ConnectionStartupInstrumentation,
    expected: &ConnectionStartupCounts,
) -> TestResult<()> {
    let RunningServer {
        address,
        shutdown_tx,
        task: server_task,
    } = start_ready_server(app_factory).await?;
    // The startup work runs under the guard, so an error or panic before the
    // server stops still aborts and awaits the serve loop. On success the
    // body sends shutdown and the guard joins within its bound.
    let ((), outcome) = server_task
        .run_and_join_within(Duration::from_secs(10), async move {
            let connections = open_startup_connections(address).await?;
            let counts_result = wait_for_counts(instrumentation, expected).await;
            drop(connections);
            let shutdown_result = shutdown_tx
                .send(())
                .map_err(|()| "server shutdown receiver was dropped");
            counts_result?;
            shutdown_result?;
            Ok::<(), TestError>(())
        })
        .await?;
    let listener_result = wait_for_listener_release(address).await;
    match outcome {
        JoinOutcome::Finished(result) => result?,
        JoinOutcome::Failed(error) => {
            return Err(format!("server task failed to join: {error}").into());
        }
        JoinOutcome::TimedOut => {
            return Err("server did not stop within 10 seconds".into());
        }
    }
    listener_result
}
