#![cfg(not(loom))]
#![expect(
    clippy::excessive_nesting,
    reason = "async closures within builder patterns are inherently nested"
)]
//! Integration tests for client connection lifecycle callbacks.
//!
//! These tests verify that the client lifecycle hooks (setup, teardown, error)
//! work correctly when the client interacts with a real server.

#![forbid(unsafe_code)]

use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicU32, AtomicUsize, Ordering},
    },
};

#[path = "common/fallible_assertions/check.rs"]
mod fallible_check;
#[path = "common/fallible_assertions/check_eq.rs"]
mod fallible_check_eq;

use fallible_check::check;
use fallible_check_eq::check_eq;
use tokio::net::TcpListener;
use wireframe::{
    client::WireframeClient,
    preamble::{read_preamble, write_preamble},
    test_helpers::ServerTaskGuard,
};
use wireframe_testing::TestResult;

/// Test that setup and teardown callbacks are both invoked for a full
/// connection lifecycle.
#[tokio::test]
async fn client_setup_and_teardown_callbacks_run() -> TestResult<()> {
    let setup_count = Arc::new(AtomicUsize::new(0));
    let teardown_count = Arc::new(AtomicUsize::new(0));
    let teardown_state = Arc::new(AtomicU32::new(0));
    let setup = setup_count.clone();
    let teardown = teardown_count.clone();
    let observed_teardown_state = teardown_state.clone();

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;

    // Server accepts and then closes
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await?;
        drop(stream); // Close immediately
        Ok::<(), wireframe::testkit::TestError>(())
    });

    let ((), server_result) = ServerTaskGuard::new(server)
        .run_and_join(async move {
            let client = WireframeClient::builder()
                .on_connection_setup(move || {
                    let setup_for_callback = setup.clone();
                    async move {
                        setup_for_callback.fetch_add(1, Ordering::SeqCst);
                        42u32
                    }
                })
                .on_connection_teardown(move |state: u32| {
                    let teardown_for_callback = teardown.clone();
                    let observed_state_for_callback = observed_teardown_state.clone();
                    async move {
                        observed_state_for_callback.store(state, Ordering::SeqCst);
                        teardown_for_callback.fetch_add(1, Ordering::SeqCst);
                    }
                })
                .connect(addr)
                .await?;

            check_eq(
                setup_count.load(Ordering::SeqCst),
                1,
                "setup callback should run exactly once",
            )?;

            client.close().await;

            check_eq(
                teardown_state.load(Ordering::SeqCst),
                42,
                "teardown should receive state from setup",
            )?;
            check_eq(
                teardown_count.load(Ordering::SeqCst),
                1,
                "teardown callback should run exactly once",
            )?;
            Ok::<(), wireframe::testkit::TestError>(())
        })
        .await?;
    server_result?;
    Ok(())
}

/// Test that the error hook is invoked when the server disconnects unexpectedly.
#[tokio::test]
async fn client_error_hook_invoked_on_disconnect() -> TestResult<()> {
    let error_count = Arc::new(AtomicUsize::new(0));
    let count = error_count.clone();

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;

    // Server accepts and then closes immediately
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await?;
        drop(stream);
        Ok::<(), wireframe::testkit::TestError>(())
    });

    let ((), server_result) = ServerTaskGuard::new(server)
        .run_and_join(async move {
            let mut client = WireframeClient::builder()
                .on_error(move |_err| {
                    let count_for_callback = count.clone();
                    async move {
                        count_for_callback.fetch_add(1, Ordering::SeqCst);
                    }
                })
                .connect(addr)
                .await?;

            // Try to receive - should fail and invoke error hook
            let result: Result<Vec<u8>, wireframe::client::ClientError> = client.receive().await;
            check(
                result.is_err(),
                format!("receive should fail after disconnect, got {result:?}"),
            )?;

            check_eq(
                error_count.load(Ordering::SeqCst),
                1,
                "error callback should be invoked on disconnect",
            )?;
            Ok::<(), wireframe::testkit::TestError>(())
        })
        .await?;
    server_result?;
    Ok(())
}

#[derive(bincode::Encode, bincode::BorrowDecode)]
struct ClientHello {
    version: u16,
}

#[derive(bincode::Encode, bincode::BorrowDecode)]
struct ServerAck {
    accepted: bool,
}

async fn serve_preamble_ack(listener: TcpListener) -> TestResult<()> {
    let (mut stream, _) = listener.accept().await?;
    let (_hello, _) = read_preamble::<_, ClientHello>(&mut stream).await?;
    write_preamble(&mut stream, &ServerAck { accepted: true }).await?;
    drop(stream);
    Ok(())
}

/// The three callback counters a lifecycle-plus-preamble scenario observes.
struct LifecycleCounters {
    setup: Arc<AtomicUsize>,
    teardown: Arc<AtomicUsize>,
    preamble: Arc<AtomicUsize>,
}

impl LifecycleCounters {
    fn new() -> Self {
        Self {
            setup: Arc::new(AtomicUsize::new(0)),
            teardown: Arc::new(AtomicUsize::new(0)),
            preamble: Arc::new(AtomicUsize::new(0)),
        }
    }
}

/// Connect with all three callbacks wired, assert them, then close.
///
/// Keeping the sequence in one helper leaves the test body short enough to
/// read at a glance, which is what `CodeScene`'s function-length rule asks for.
async fn drive_lifecycle_client(counters: &LifecycleCounters, addr: SocketAddr) -> TestResult {
    use futures::FutureExt;

    let (setup, teardown, preamble) = (
        Arc::clone(&counters.setup),
        Arc::clone(&counters.teardown),
        Arc::clone(&counters.preamble),
    );
    let client = WireframeClient::builder()
        .with_preamble(ClientHello { version: 1 })
        .on_preamble_success(move |_preamble, stream| {
            let preamble_for_callback = preamble.clone();
            async move {
                preamble_for_callback.fetch_add(1, Ordering::SeqCst);
                let (ack, leftover) = read_preamble::<_, ServerAck>(stream).await.map_err(|e| {
                    std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string())
                })?;
                if !ack.accepted {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "server should accept preamble",
                    ));
                }
                Ok(leftover)
            }
            .boxed()
        })
        .on_connection_setup(move || {
            let setup_for_callback = setup.clone();
            async move {
                setup_for_callback.fetch_add(1, Ordering::SeqCst);
                "session-state"
            }
        })
        .on_connection_teardown(move |_: &str| {
            let teardown_for_callback = teardown.clone();
            async move {
                teardown_for_callback.fetch_add(1, Ordering::SeqCst);
            }
        })
        .connect(addr)
        .await?;

    check_eq(
        counters.preamble.load(Ordering::SeqCst),
        1,
        "preamble callback should run",
    )?;
    check_eq(
        counters.setup.load(Ordering::SeqCst),
        1,
        "setup callback should run",
    )?;

    client.close().await;

    check_eq(
        counters.teardown.load(Ordering::SeqCst),
        1,
        "teardown callback should run",
    )?;
    Ok(())
}

/// Test that lifecycle hooks can be combined with preamble callbacks.
#[tokio::test]
async fn client_lifecycle_hooks_work_with_preamble() -> TestResult<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let server = tokio::spawn(serve_preamble_ack(listener));
    let counters = LifecycleCounters::new();

    let ((), server_result) = ServerTaskGuard::new(server)
        .run_and_join(drive_lifecycle_client(&counters, addr))
        .await?;
    server_result
}
