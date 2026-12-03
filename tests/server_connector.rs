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

use futures::poll;
use parked_response::{
    HeldClient,
    STEP_TIMEOUT,
    build_request,
    held_app,
    open_held_request,
    release_handler,
};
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
        other => {
            return Err(TestError::Msg(format!(
                "expected the typed factory error, got {other:?}"
            )));
        }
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
    handle.shutdown().await
}

#[tokio::test]
async fn connector_failure_drains_before_returning_the_original_error() -> TestResult {
    let release = Arc::new(Notify::new());
    let server = WireframeServer::from_app(held_app(Arc::clone(&release))?).workers(1);
    let request = build_request()?;
    let (peer_tx, peer_rx) = oneshot::channel();
    let mut helper = Box::pin(spawn_wireframe_server_and_connect(
        server,
        move |addr| async move { parked_connector(addr, &request, peer_tx).await },
    ));

    let (addr, peer) = tokio::select! {
        result = &mut helper => {
            return Err(TestError::Msg(format!(
                "the helper returned before the response was parked: {result:?}"
            )));
        }
        captured = peer_rx => captured.map_err(|_| {
            TestError::Msg("the connector never captured its peer".to_owned())
        })?,
    };

    tokio::select! {
        result = &mut helper => {
            return Err(TestError::Msg(format!(
                "the helper returned before the drain completed: {result:?}"
            )));
        }
        released = wait_for_listener_release(addr) => released?,
    }
    ensure(
        poll!(helper.as_mut()).is_pending(),
        "the helper must await the parked response",
    )?;

    release_handler(peer, &release).await?;
    let result = timeout(STEP_TIMEOUT, helper)
        .await
        .map_err(|_| TestError::Msg("the connector failure never resolved".to_owned()))?;
    match result {
        Err(TestError::Io(error)) if error.to_string() == SENTINEL => Ok(()),
        other => Err(TestError::Msg(format!(
            "expected the connector sentinel, got {other:?}"
        ))),
    }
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
            return Err(TestError::Msg(format!(
                "the helper returned while the connector was parked: {result:?}"
            )));
        }
        captured = addr_rx => captured.map_err(|_| {
            TestError::Msg("the connector never published the ready address".to_owned())
        })?,
    };
    drop(helper);
    wait_for_listener_release(addr).await
}

/// Report whether a combined message puts the connector cause first.
fn connector_cause_first(message: &str) -> bool {
    let connector = message.find(CONNECTOR_PREFIX);
    let shutdown = message.find(SHUTDOWN_MARKER);
    match (connector, shutdown) {
        (Some(connector_at), Some(shutdown_at)) => {
            connector_at < shutdown_at
                && message
                    .get(connector_at..shutdown_at)
                    .is_some_and(|between| between.contains(SENTINEL))
        }
        _ => false,
    }
}

#[tokio::test]
async fn public_helper_reports_a_timed_out_drain_after_the_connector_cause() -> TestResult {
    let release = Arc::new(Notify::new());
    let server = WireframeServer::from_app(held_app(Arc::clone(&release))?).workers(1);
    let request = build_request()?;
    let (peer_tx, peer_rx) = oneshot::channel();
    let mut helper = Box::pin(spawn_wireframe_server_and_connect(
        server,
        move |addr| async move {
            let peer = open_held_request(addr, &request).await?;
            drop(peer_tx.send(peer));
            Err::<(), TestError>(TestError::Io(io::Error::other(SENTINEL)))
        },
    ));

    let peer = tokio::select! {
        biased;
        captured = peer_rx => captured.map_err(|_| {
            TestError::Msg("the connector never parked its request".to_owned())
        })?,
        result = &mut helper => {
            return Err(TestError::Msg(format!(
                "the helper returned before the request was parked: {result:?}"
            )));
        }
    };

    let result = timeout(DUAL_DRAIN_STEP, helper).await.map_err(|_| {
        TestError::Msg("the helper never returned after its drain bound".to_owned())
    })?;
    release.notify_one();
    drop(peer);
    let Err(TestError::Msg(message)) = &result else {
        return Err(TestError::Msg(format!(
            "expected the combined drain message, got {result:?}"
        )));
    };
    if connector_cause_first(message) {
        Ok(())
    } else {
        Err(TestError::Msg(format!(
            "expected the connector cause before the shutdown cause, got {message}"
        )))
    }
}
