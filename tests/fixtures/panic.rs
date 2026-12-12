//! `PanicWorld` fixture for rstest-bdd tests.
//!
//! Provides test fixtures to ensure the server remains resilient when
//! connection setup handlers panic before a client fully connects.

use std::net::SocketAddr;

use rstest::fixture;
use tokio::{net::TcpStream, sync::oneshot};
use wireframe::server::WireframeServer;
/// `TestResult` for step definitions.
pub use wireframe_testing::TestResult;
use wireframe_testing::{TestApp, unused_listener};

#[derive(Debug)]
struct PanicServer {
    addr: SocketAddr,
    shutdown: Option<oneshot::Sender<()>>,
    handle: tokio::task::JoinHandle<()>,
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

        let handle = tokio::spawn(async move {
            if let Err(err) = server
                .ready_signal(tx_ready)
                .run_with_shutdown(async {
                    drop(rx_shutdown.await);
                })
                .await
            {
                tracing::error!("server task failed: {err}");
            }
        });
        rx_ready.await.map_err(|_| "Server did not signal ready")?;

        Ok(Self {
            addr,
            shutdown: Some(tx_shutdown),
            handle,
        })
    }
}

impl Drop for PanicServer {
    fn drop(&mut self) {
        use std::{thread, time::Duration};

        if let Some(tx) = self.shutdown.take() {
            let _signal_sent = tx.send(());
        }
        let timeout = Duration::from_secs(5);
        let handle = self.handle.abort_handle();
        thread::spawn(move || {
            thread::sleep(timeout);
            handle.abort();
        });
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
        let server = PanicServer::spawn().await?;
        self.server.replace(server);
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
    /// count.
    pub async fn verify_and_shutdown(&mut self) -> TestResult {
        if self.attempts != 2 {
            return Err("expected two successful connection attempts".into());
        }
        // dropping PanicServer will shut it down
        self.server.take();
        tokio::task::yield_now().await;
        Ok(())
    }
}

impl Drop for PanicWorld {
    fn drop(&mut self) { self.server.take(); }
}
