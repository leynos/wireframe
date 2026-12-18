//! Harness cases with a request parked inside its handler.
//!
//! These are the cases that need PRE-1's listener release: while a response is
//! in flight, the socket must already be closed once the accept loops exit, so
//! a drop or a bounded shutdown is observable without waiting for the handler.
//!
//! The parked two-frame response itself lives in
//! `tests/common/parked_response.rs`, shared with the connector integration
//! target.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

#[path = "common/parked_response.rs"]
mod parked_response;

use std::{net::SocketAddr, sync::Arc, time::Duration};

use parked_response::{
    HeldClient,
    STEP_TIMEOUT,
    build_request,
    held_app,
    open_held_request,
    release_handler,
};
use rstest::rstest;
use tokio::{
    runtime::Builder,
    sync::Notify,
    time::{Instant, timeout},
};
use wireframe::{server::WireframeServer, test_helpers::ServerTaskGuard};
use wireframe_testing::{
    RunningWireframeServer,
    ServerHarnessOptions,
    ShutdownOutcome,
    TestError,
    TestResult,
    spawn_wireframe_server,
    spawn_wireframe_server_with_options,
    wait_for_listener_release,
};

/// Window used to show that something did not wait.
const NOT_YET: Duration = Duration::from_millis(100);
/// Bound for a repeated shutdown after a timeout, as the plan specifies.
const RETRY_WITHIN: Duration = Duration::from_millis(50);

/// Fail the test when `condition` does not hold.
fn ensure(condition: bool, message: impl Into<String>) -> TestResult {
    if condition {
        Ok(())
    } else {
        Err(TestError::Msg(message.into()))
    }
}

/// Send the held request, waiting until its first frame has arrived.
async fn park_request(addr: SocketAddr) -> TestResult<HeldClient> {
    let request = build_request()?;
    open_held_request(addr, &request).await
}

#[rstest]
#[case(false)]
#[case(true)]
#[tokio::test]
async fn drop_inside_runtime_releases_listener(#[case] park_handlers: bool) -> TestResult {
    let release = Arc::new(Notify::new());
    let app = held_app(Arc::clone(&release))?;
    let server = WireframeServer::from_app(app).workers(1);
    let handle = spawn_wireframe_server(server).await?;
    let addr = handle.local_addr();
    let client = if park_handlers {
        Some(park_request(addr).await?)
    } else {
        None
    };

    let dropped_at = Instant::now();
    drop(handle);
    ensure(
        dropped_at.elapsed() < NOT_YET,
        "drop must return without awaiting the drain",
    )?;
    wait_for_listener_release(addr).await?;

    if let Some(parked_client) = client {
        release_handler(parked_client, &release).await?;
    }
    Ok(())
}

#[rstest]
#[case(false)]
#[case(true)]
#[test]
fn drop_outside_runtime_releases_listener(#[case] park_handlers: bool) -> TestResult {
    let runtime = Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|error| TestError::Msg(format!("runtime build failed: {error}")))?;
    let (handle, addr, client, release) = runtime.block_on(async {
        let release = Arc::new(Notify::new());
        let app = held_app(Arc::clone(&release))?;
        let server = WireframeServer::from_app(app).workers(1);
        let handle = spawn_wireframe_server(server).await?;
        let addr = handle.local_addr();
        let client = if park_handlers {
            Some(park_request(addr).await?)
        } else {
            None
        };
        Ok::<_, TestError>((handle, addr, client, release))
    })?;

    // The dropping thread has no runtime of its own; the runtime stays alive
    // on this thread so the supervisor can observe the cancellation.
    std::thread::spawn(move || drop(handle))
        .join()
        .map_err(|_| TestError::Msg("the dropping thread panicked".into()))?;
    runtime.block_on(wait_for_listener_release(addr))?;

    if let Some(parked_client) = client {
        runtime.block_on(release_handler(parked_client, &release))?;
    }
    Ok(())
}

#[rstest]
#[case(Duration::from_millis(300), true)]
#[case(Duration::from_secs(5), false)]
#[tokio::test]
async fn shutdown_bound_is_reported(
    #[case] bound: Duration,
    #[case] expect_timeout: bool,
) -> TestResult {
    let release = Arc::new(Notify::new());
    let app = held_app(Arc::clone(&release))?;
    let server = WireframeServer::from_app(app).workers(1);
    let options = ServerHarnessOptions::default()
        .with_readiness_timeout(Some(STEP_TIMEOUT))
        .with_shutdown_timeout(Some(bound));
    let mut handle = spawn_wireframe_server_with_options(server, None, options).await?;
    let addr = handle.local_addr();
    let client = park_request(addr).await?;

    if expect_timeout {
        timeout_shutdown_case(&mut handle, addr, client, &release).await
    } else {
        generous_shutdown_case(&mut handle, client, &release).await
    }
}

/// Drive the bounded case: report the timeout, then complete after releasing.
async fn timeout_shutdown_case(
    handle: &mut RunningWireframeServer,
    addr: SocketAddr,
    client: HeldClient,
    release: &Notify,
) -> TestResult {
    let first = handle.shutdown().await;
    ensure(
        matches!(first, Err(TestError::Timeout(_))),
        format!("a short bound must report a timeout, got {first:?}"),
    )?;
    ensure(
        handle.shutdown_outcome() == Some(ShutdownOutcome::TimedOut),
        "the timeout must be recorded",
    )?;

    let repeated_at = Instant::now();
    let repeated = handle.shutdown().await;
    ensure(
        matches!(repeated, Err(TestError::Timeout(_))),
        "a repeated call after a timeout must re-check without blocking",
    )?;
    ensure(
        repeated_at.elapsed() < RETRY_WITHIN,
        "the repeated call must not add a blocking wait",
    )?;

    // The listener is released before the drain finishes, so the address is
    // refused while the request is still parked.
    wait_for_listener_release(addr).await?;
    release_handler(client, release).await?;
    await_completion_after_release(handle).await
}

/// Poll the handle until the drain completes once nothing is in flight.
async fn await_completion_after_release(handle: &mut RunningWireframeServer) -> TestResult {
    let deadline = Instant::now() + STEP_TIMEOUT;
    loop {
        if handle.shutdown().await.is_ok() {
            break;
        }
        ensure(
            Instant::now() < deadline,
            "the drain did not complete after the handler was released",
        )?;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    ensure(
        handle.shutdown_outcome() == Some(ShutdownOutcome::Completed),
        "the concluding call must record completion",
    )
}

/// Drive the generous case: release from a second task while the drain waits.
async fn generous_shutdown_case(
    handle: &mut RunningWireframeServer,
    client: HeldClient,
    release: &Arc<Notify>,
) -> TestResult {
    let gate = Arc::clone(release);
    let releaser = ServerTaskGuard::new(tokio::spawn(async move {
        tokio::time::sleep(NOT_YET).await;
        gate.notify_one();
    }));
    let ((), _releaser_outcome) = releaser
        .run_and_abort(async move {
            let result = timeout(STEP_TIMEOUT, handle.shutdown())
                .await
                .map_err(|_| TestError::Msg("a generous bound must not time out".into()))?;
            result?;
            ensure(
                handle.shutdown_outcome() == Some(ShutdownOutcome::Completed),
                "a generous bound must record completion",
            )?;
            drop(client);
            Ok::<(), TestError>(())
        })
        .await?;
    Ok(())
}
