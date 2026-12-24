//! `PanicWorld` fixture for rstest-bdd tests.
//!
//! Provides test fixtures to ensure the server remains resilient when
//! connection setup handlers panic before a client fully connects.

use std::net::SocketAddr;

use rstest::fixture;
use tokio::{net::TcpStream, sync::oneshot};
use wireframe::{
    server::WireframeServer,
    test_helpers::{JoinOutcome, ServerTaskGuard},
};
/// `TestResult` for step definitions.
pub use wireframe_testing::TestResult;
use wireframe_testing::{TestApp, unused_listener};

/// Upper bound on the panic server's shutdown drain.
///
/// The server signals readiness and shuts down on request, so a natural join
/// ends with the shutdown signal. The bound exists only so a serve loop that
/// fails to drain cannot hang the scenario; the guard aborts and awaits the
/// task when it expires.
const SHUTDOWN_BOUND: std::time::Duration = std::time::Duration::from_secs(5);

/// A server whose connection setup always panics, guarded until shutdown.
#[derive(Debug)]
struct PanicServer {
    addr: SocketAddr,
    shutdown: Option<oneshot::Sender<()>>,
    handle: Option<ServerTaskGuard<Result<(), wireframe::server::ServerError>>>,
}

impl PanicServer {
    async fn spawn() -> TestResult<Self> {
        // `WireframeServer` takes a factory returning the app itself, so a
        // construction failure has nowhere to go. The app is a fixed
        // construction that cannot fail in practice, so a failure here is a
        // harness bug and this is the single deliberate panic boundary.
        let factory = || match TestApp::new()
            .and_then(|app| app.on_connection_setup(|_| async { panic!("boom") }))
        {
            Ok(app) => app,
            Err(err) => panic!("failed to build the panic app: {err}"),
        };
        let listener = unused_listener()?;
        let server = WireframeServer::new(factory)
            .workers(1)
            .bind_existing_listener(listener)?;
        let addr = server.local_addr().ok_or("Failed to get server address")?;
        let (tx_shutdown, rx_shutdown) = oneshot::channel();
        let (tx_ready, rx_ready) = oneshot::channel();

        // The task returns the serve loop's own result, so `shutdown_and_join`
        // can report a server-side failure instead of a bare success.
        let guard = ServerTaskGuard::new(tokio::spawn(async move {
            server
                .ready_signal(tx_ready)
                .run_with_shutdown(async {
                    drop(rx_shutdown.await);
                })
                .await
        }));

        // The guard exists before the readiness wait, so a cancelled or failed
        // wait cannot lose ownership of the task.
        if let Err(error) = rx_ready.await {
            let cleanup = guard.abort_and_join().await;
            let message = match cleanup {
                Ok(Some(Err(server_error))) => format!(
                    "Server did not signal ready ({error}); serve loop failed: {server_error}"
                ),
                Ok(_) => format!("Server did not signal ready: {error}"),
                Err(join_error) => {
                    format!(
                        "Server did not signal ready ({error}); server task failed: {join_error}"
                    )
                }
            };
            return Err(message.into());
        }

        Ok(Self {
            addr,
            shutdown: Some(tx_shutdown),
            handle: Some(guard),
        })
    }

    /// Signal shutdown and wait for the serve loop, bounded by [`SHUTDOWN_BOUND`].
    ///
    /// # Errors
    ///
    /// Returns an error if the server task panicked, or if it failed to drain
    /// within the bound. An expired bound has already aborted and awaited the
    /// task, so the scenario fails knowing nothing is still running.
    async fn shutdown_and_join(&mut self) -> TestResult {
        if let Some(tx) = self.shutdown.take() {
            let _signal_sent = tx.send(());
        }
        let Some(guard) = self.handle.take() else {
            return Ok(());
        };
        match guard.join_within(SHUTDOWN_BOUND).await {
            JoinOutcome::Finished(outcome) => {
                outcome.map_err(|error| format!("panic server serve loop failed: {error}").into())
            }
            JoinOutcome::Failed(error) => Err(format!("panic server task failed: {error}").into()),
            JoinOutcome::TimedOut => {
                Err(format!("panic server did not drain within {SHUTDOWN_BOUND:?}").into())
            }
        }
    }
}

/// Test world that drives a server which intentionally panics during setup.
#[derive(Debug)]
pub struct PanicWorld {
    runtime: tokio::runtime::Runtime,
    server: Option<PanicServer>,
    attempts: usize,
}

/// Fixture for `PanicWorld`.
///
/// # Errors
///
/// Returns an error if Tokio runtime initialization fails.
// rustfmt collapses simple fixtures into one line, which triggers unused_braces.
#[rustfmt::skip]
#[fixture]
pub fn panic_world() -> TestResult<PanicWorld> {
    Ok(PanicWorld {
        runtime: tokio::runtime::Runtime::new()
            .map_err(|error| format!("panic resilience fixture setup failed: {error}"))?,
        server: None,
        attempts: 0,
    })
}

impl PanicWorld {
    /// Return a handle for driving async steps on the scenario's shared runtime.
    pub fn handle(&self) -> tokio::runtime::Handle { self.runtime.handle().clone() }

    /// Start a server that panics during connection setup.
    ///
    /// # Errors
    /// Returns an error if building the app factory or binding the server
    /// fails.
    pub async fn start_panic_server(&mut self) -> TestResult {
        // Reap any server a previous scenario left behind before replacing it.
        if let Some(mut previous) = self.server.take() {
            previous.shutdown_and_join().await?;
        }
        self.server = Some(PanicServer::spawn().await?);
        Ok(())
    }

    /// Connect to the running server once.
    ///
    /// # Errors
    /// Returns an error if the server address is unknown or the connection
    /// attempt fails.
    pub async fn connect_once(&mut self) -> TestResult {
        let addr = self.server.as_ref().ok_or("Server not started")?.addr;
        TcpStream::connect(addr).await?;
        self.attempts += 1;
        Ok(())
    }

    /// Verify both connections succeeded and shut down the server.
    ///
    /// # Errors
    /// Returns an error if the connection attempts do not match the expected
    /// count, or if the server task failed or did not drain.
    pub async fn verify_and_shutdown(&mut self) -> TestResult {
        if self.attempts != 2 {
            return Err("expected two successful connection attempts".into());
        }
        let Some(mut server) = self.server.take() else {
            return Ok(());
        };
        server.shutdown_and_join().await
    }
}

impl Drop for PanicWorld {
    /// Stop and await any remaining server task before the world goes away.
    fn drop(&mut self) {
        let Some(mut server) = self.server.take() else {
            return;
        };
        let _cleanup = self.runtime.block_on(server.shutdown_and_join());
    }
}
