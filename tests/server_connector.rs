//! Integration tests for the caller-supplied connector helper.
//!
//! These cases prove the public contract of
//! `wireframe_testing::spawn_wireframe_server_and_connect`: a failed startup
//! never calls the connector, a successful startup calls it once with the
//! ready address, a failed connector drains the server before returning its
//! own error, and dropping the helper while connecting stops the server.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

#[path = "common/parked_response.rs"]
mod parked_response;

use std::{
    io,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

#[path = "../wireframe_testing/src/test_attempt.rs"]
mod test_attempt;
use parked_response::{
    HeldClient,
    STEP_TIMEOUT,
    build_request,
    held_app,
    open_held_request,
    release_handler,
};
use test_attempt::Attempt;
use tokio::{
    sync::{Notify, oneshot},
    time::timeout,
};
use wireframe::{
    app::WireframeApp,
    client::WireframeClient,
    message::Message,
    server::{ServerError, WireframeServer},
};
use wireframe_testing::{
    CommonTestEnvelope,
    Echo,
    TestError,
    TestResult,
    echo_app_factory,
    spawn_wireframe_server_and_connect,
    wait_for_listener_release,
};

/// Typed sentinel the parked connector reports.
const SENTINEL: &str = "connector sentinel";
/// Correlation identifier used by the successful exchange.
const CORRELATION: u64 = 7;
/// Slack above the helper's default five-second drain bound.
const DUAL_DRAIN_STEP: Duration = Duration::from_secs(10);
/// Prefix the combined message gives the connector cause.
const CONNECTOR_PREFIX: &str = "connector failed: io error: ";
/// Marker the combined message uses for the shutdown cause.
const SHUTDOWN_MARKER: &str = "; server shutdown also failed: ";

/// Fail the test when `condition` does not hold.
fn ensure(condition: bool, message: impl Into<String>) -> TestResult {
    if condition {
        Ok(())
    } else {
        Err(TestError::Msg(message.into()))
    }
}

/// Connector that opens a parked request, hands its peer over, then fails.
async fn parked_connector(
    addr: SocketAddr,
    request: &[u8],
    peer_tx: oneshot::Sender<(SocketAddr, HeldClient)>,
) -> TestResult<()> {
    let peer = open_held_request(addr, request).await?;
    drop(peer_tx.send((addr, peer)));
    Err(TestError::Io(io::Error::other(SENTINEL)))
}

#[tokio::test]
async fn startup_failure_calls_the_connector_zero_times() -> TestResult {
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&calls);
    let server = WireframeServer::new(|| -> Result<WireframeApp, io::Error> {
        Err(io::Error::other("refused by the connector test factory"))
    })
    .workers(1);

    let result = spawn_wireframe_server_and_connect(server, move |_addr| {
        observed.fetch_add(1, Ordering::SeqCst);
        async { Ok::<_, TestError>(()) }
    })
    .await;

    match result {
        Err(TestError::Server(ServerError::FactoryBuild(_))) => {}
        Ok((mut returned_server, ())) => {
            let _cleanup = returned_server.shutdown().await;
            return Err("expected the typed factory error, got a running server".into());
        }
        Err(error) => return Err(format!("expected the typed factory error, got {error}").into()),
    }
    ensure(
        calls.load(Ordering::SeqCst) == 0,
        "the connector must not run after a failed startup",
    )
}

#[tokio::test]
async fn ready_server_calls_the_connector_once_with_its_address() -> TestResult {
    let counter = Arc::new(AtomicUsize::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let server = WireframeServer::new(echo_app_factory(&counter)).workers(1);
    let request = CommonTestEnvelope::new(1, Some(CORRELATION), Echo(42).to_bytes()?);
    let observed = Arc::clone(&calls);

    let (mut handle, (connector_addr, reply)) =
        spawn_wireframe_server_and_connect(server, move |addr| async move {
            observed.fetch_add(1, Ordering::SeqCst);
            let mut client = WireframeClient::builder().connect(addr).await?;
            let reply: CommonTestEnvelope = client.call(&request).await?;
            client.close().await;
            Ok((addr, reply))
        })
        .await?;

    let assertions = (|| -> TestResult {
        ensure(
            calls.load(Ordering::SeqCst) == 1,
            "the connector must run exactly once",
        )?;
        ensure(
            connector_addr == handle.local_addr(),
            "the connector must receive the handle's address",
        )?;
        ensure(
            reply.correlation_id == Some(CORRELATION),
            "the reply must carry the request correlation",
        )?;
        let (echo, consumed) = Echo::from_bytes(&reply.payload)?;
        ensure(echo == Echo(42), "the reply must carry the echoed payload")?;
        ensure(
            consumed == reply.payload.len(),
            "the reply decoder must consume every payload byte",
        )?;
        Ok(())
    })();
    let cleanup = handle.shutdown().await;
    assertions?;
    cleanup
}

/// One ready server address and the peer holding its response open.
type CapturedPeer = (SocketAddr, HeldClient);

/// Finish both observations even when reading the parked response fails.
async fn settle_captured_peer(captured: Option<CapturedPeer>, release: &Notify) -> TestResult {
    let Some((addr, peer)) = captured else {
        return Ok(());
    };
    let response = release_handler(peer, release).await;
    let listener = wait_for_listener_release(addr).await;
    response.and(listener)
}

/// Capture the held peer while keeping an early operation result owned.
async fn capture_held_peer<F: std::future::Future>(
    helper: &mut Attempt<F>,
    receiver: oneshot::Receiver<CapturedPeer>,
) -> (Option<CapturedPeer>, TestResult) {
    tokio::select! {
        biased;
        captured = receiver => captured.map_or_else(
            |_| (None, Err("the connector never captured its peer".into())),
            |peer| (Some(peer), Ok(())),
        ),
        () = helper.ready() => (
            None,
            Err("the helper returned before the response was parked".into()),
        ),
    }
}

/// The clean-drain case must remain pending while its response is parked.
async fn observe_connector_drain<F: std::future::Future>(
    helper: &mut Attempt<F>,
    addr: SocketAddr,
    dual_failure: bool,
) -> TestResult {
    if dual_failure {
        return Ok(());
    }
    tokio::select! {
        () = helper.ready() => return Err("the helper returned before the drain completed".into()),
        released = wait_for_listener_release(addr) => released?,
    }
    ensure(
        !helper.poll_ready().await,
        "the helper must await the parked response",
    )
}

/// Keep the peer parked only when exercising a deliberate drain timeout.
fn prepare_drain(release: &Notify, dual_failure: bool, failed: bool) -> Duration {
    if !dual_failure || failed {
        release.notify_one();
    }
    if dual_failure {
        DUAL_DRAIN_STEP
    } else {
        STEP_TIMEOUT
    }
}

/// Retain the public helper while observing its drain and releasing held work.
async fn retained_connector_failure(dual_failure: bool) -> TestResult<TestError> {
    let release = Arc::new(Notify::new());
    let server = WireframeServer::from_app(held_app(Arc::clone(&release))?).workers(1);
    let request = build_request()?;
    let (peer_tx, peer_rx) = oneshot::channel();
    let mut helper = Attempt::new(spawn_wireframe_server_and_connect(
        server,
        move |addr| async move { parked_connector(addr, &request, peer_tx).await },
    ));
    let (captured, mut observation) = capture_held_peer(&mut helper, peer_rx).await;
    if observation.is_ok()
        && let Some((addr, _)) = &captured
    {
        observation = observe_connector_drain(&mut helper, *addr, dual_failure).await;
    }
    let bound = prepare_drain(&release, dual_failure, observation.is_err());
    let (result, watchdog) = helper.finish(bound, || release.notify_one()).await;
    release.notify_one();
    let peer_cleanup = settle_captured_peer(captured, &release).await;
    let error = match result {
        Err(error) => error,
        Ok((mut returned_server, ())) => {
            let _cleanup = returned_server.shutdown().await;
            TestError::Msg("the connector unexpectedly succeeded".to_owned())
        }
    };
    watchdog?;
    observation?;
    peer_cleanup?;
    Ok(error)
}

#[test]
fn connector_failure_drains_before_returning_the_original_error() -> TestResult {
    test_attempt::test_runtime::run(
        async move {
            match retained_connector_failure(false).await? {
                TestError::Io(error) if error.to_string() == SENTINEL => Ok(()),
                other => Err(format!("expected the connector sentinel, got {other:?}").into()),
            }
        },
        DUAL_DRAIN_STEP + STEP_TIMEOUT,
    )?
}

#[tokio::test]
async fn dropping_the_helper_while_connecting_stops_the_server() -> TestResult {
    let counter = Arc::new(AtomicUsize::new(0));
    let server = WireframeServer::new(echo_app_factory(&counter)).workers(1);
    let (addr_tx, addr_rx) = oneshot::channel();
    let mut helper = Box::pin(spawn_wireframe_server_and_connect(
        server,
        move |addr| async move {
            let _published = addr_tx.send(addr);
            std::future::pending::<TestResult<()>>().await
        },
    ));

    let addr = tokio::select! {
        result = &mut helper => {
            if let Ok((mut returned_server, ())) = result { let _cleanup = returned_server.shutdown().await; }
            return Err("the helper returned while the connector was parked".into());
        }
        captured = addr_rx => {
            let Ok(addr) = captured else {
                if let Ok((mut returned_server, ())) = helper.await { let _cleanup = returned_server.shutdown().await; }
                return Err("the connector never published the ready address".into());
            };
            addr
        },
    };
    drop(helper);
    wait_for_listener_release(addr).await
}

#[test]
fn public_helper_reports_a_timed_out_drain_after_the_connector_cause() -> TestResult {
    test_attempt::test_runtime::run(
        async move {
            let result: TestResult<()> = Err(retained_connector_failure(true).await?);
            let Err(TestError::Msg(message)) = &result else {
                return Err(TestError::Msg(format!(
                    "expected the combined drain message, got {result:?}"
                )));
            };
            let elapsed = timeout(Duration::ZERO, std::future::pending::<()>())
                .await
                .expect_err("a zero timeout must elapse");
            let expected = format!("{CONNECTOR_PREFIX}{SENTINEL}{SHUTDOWN_MARKER}{elapsed}");
            if *message == expected {
                Ok(())
            } else {
                Err(TestError::Msg(format!(
                    "expected {expected:?}, got {message:?}"
                )))
            }
        },
        DUAL_DRAIN_STEP + STEP_TIMEOUT,
    )?
}
