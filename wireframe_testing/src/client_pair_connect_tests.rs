//! Pair-level coverage for the connect-failure path.
//!
//! A deterministic connect failure through the public pair helper needs a
//! controlled socket race or a failing preamble callback. These cases use the
//! private seam to inject the failure and, for the dual-failure case, to bound
//! the drain; one case also drives the production `builder.connect` path with
//! a failing preamble callback. Together they prove the pair awaits the drain
//! before returning and keeps the client's own error rather than a combined
//! message.

use std::{
    future::Future,
    io,
    net::SocketAddr,
    panic::AssertUnwindSafe,
    pin::Pin,
    sync::Arc,
    time::Duration,
};

use futures::{FutureExt, poll};
use tokio::{
    io::AsyncWriteExt,
    net::TcpStream,
    sync::{Notify, oneshot},
    time::timeout,
};
use wireframe::{
    app::{Envelope, Handler, WireframeApp},
    client::{ClientError, WireframeClientBuilder},
    serializer::{BincodeSerializer, Serializer},
};

use super::{PairClient, PairStart, WireframePair, start_pair, start_pair_with};
use crate::{
    ServerHarnessOptions,
    TestError,
    TestResult,
    integration_helpers::unused_listener,
    wait_for_listener_release,
};

/// Route whose handler parks the request until released.
const HELD_ROUTE: u32 = 63;
/// Upper bound for a step that must complete.
const STEP_TIMEOUT: Duration = Duration::from_secs(5);
/// Diagnostic the controlled connector reports.
const SENTINEL: &str = "pair connect refused by the test";
/// Diagnostic the failing preamble callback reports.
const PREAMBLE_SENTINEL: &str = "preamble refused by the test";

/// Raw client holding a parked request open.
type HeldClient = TcpStream;
/// Boxed pair attempt under test.
type PairAttempt = Pin<Box<dyn Future<Output = TestResult<WireframePair>>>>;

/// One pair attempt whose connector has parked a request.
struct ParkedAttempt {
    /// The pair attempt under test.
    attempt: PairAttempt,
    /// Connection handed over once the handler has the request.
    peer_rx: oneshot::Receiver<HeldClient>,
    /// Loopback address the server is bound to.
    addr: SocketAddr,
    /// Release signal for the parked handler.
    release: Arc<Notify>,
}

/// Handle a request by signalling arrival and waiting for release.
fn held_handler(started: Arc<Notify>, release: Arc<Notify>) -> Handler<Envelope> {
    Arc::new(move |_request: &Envelope, _| {
        let handler_started = Arc::clone(&started);
        let handler_release = Arc::clone(&release);
        Box::pin(async move {
            handler_started.notify_one();
            handler_release.notified().await;
        })
    })
}

/// Build the parked-request application.
fn held_app(started: Arc<Notify>, release: Arc<Notify>) -> TestResult<WireframeApp> {
    Ok(WireframeApp::default().route(HELD_ROUTE, held_handler(started, release))?)
}

/// Encode one request for the held route.
fn build_request() -> TestResult<Vec<u8>> {
    let encoded = BincodeSerializer.serialize(&Envelope::new(HELD_ROUTE, Some(7), Vec::new()))?;
    let mut codec = WireframeApp::<BincodeSerializer, (), Envelope>::default().length_codec();
    Ok(crate::encode_frame(&mut codec, encoded)?)
}

/// Send one held request and return the connection that keeps it open.
async fn park_request(addr: SocketAddr, request: &[u8]) -> TestResult<HeldClient> {
    let mut client = TcpStream::connect(addr).await?;
    client.write_all(request).await?;
    Ok(client)
}

/// Open a held request, hand its connection to the test, then fail.
async fn park_then_fail(
    addr: SocketAddr,
    request: &[u8],
    started: Arc<Notify>,
    peer_tx: oneshot::Sender<HeldClient>,
) -> TestResult<PairClient> {
    let peer = park_request(addr, request).await?;
    timeout(STEP_TIMEOUT, started.notified())
        .await
        .map_err(|_| TestError::Msg("the handler never received the request".to_owned()))?;
    drop(peer_tx.send(peer));
    Err(TestError::Client(ClientError::from(io::Error::other(
        SENTINEL,
    ))))
}

/// Stage one pair attempt with a parked, in-flight request.
fn stage(shutdown_timeout: Option<Duration>) -> TestResult<ParkedAttempt> {
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let listener = unused_listener()?;
    let addr = listener.local_addr()?;
    let factory = {
        let handler_started = Arc::clone(&started);
        let handler_release = Arc::clone(&release);
        move || held_app(Arc::clone(&handler_started), Arc::clone(&handler_release))
    };
    let request = build_request()?;
    let (peer_tx, peer_rx) = oneshot::channel();
    let options = ServerHarnessOptions::default()
        .with_readiness_timeout(None)
        .with_shutdown_timeout(shutdown_timeout);
    let attempt = Box::pin(start_pair_with(
        PairStart {
            app_factory: factory,
            listener,
            options,
        },
        |builder| builder,
        move |_builder, ready| async move { park_then_fail(ready, &request, started, peer_tx).await },
    ));
    Ok(ParkedAttempt {
        attempt,
        peer_rx,
        addr,
        release,
    })
}

/// The pair awaits an unbounded drain and keeps the client's own error.
#[tokio::test]
async fn connect_failure_awaits_the_drain_and_keeps_the_client_error() -> TestResult {
    let ParkedAttempt {
        mut attempt,
        peer_rx,
        addr,
        release,
    } = stage(None)?;

    let peer = tokio::select! {
        result = &mut attempt => {
            return Err(TestError::Msg(format!(
                "the pair returned before the request was parked: {result:?}"
            )));
        }
        captured = peer_rx => captured.map_err(|_| {
            TestError::Msg("the connector never parked its request".to_owned())
        })?,
    };

    // The listener is released when the drain starts; the pair must still be
    // waiting because the parked request has not finished.
    tokio::select! {
        result = &mut attempt => {
            return Err(TestError::Msg(format!(
                "the pair returned before the drain completed: {result:?}"
            )));
        }
        released = wait_for_listener_release(addr) => released?,
    }
    if !poll!(attempt.as_mut()).is_pending() {
        return Err(TestError::Msg("the pair must await the drain".to_owned()));
    }

    release.notify_one();
    drop(peer);
    let result = timeout(STEP_TIMEOUT, attempt)
        .await
        .map_err(|_| TestError::Msg("the pair never resolved".to_owned()))?;
    match result {
        Err(TestError::Client(error)) if error.to_string().contains(SENTINEL) => Ok(()),
        other => Err(TestError::Msg(format!(
            "expected the connector client error, got {other:?}"
        ))),
    }
}

/// A dual failure still returns the client's own error, not a combined one.
#[tokio::test]
async fn dual_failure_keeps_the_client_error() -> TestResult {
    let ParkedAttempt {
        mut attempt,
        peer_rx,
        ..
    } = stage(Some(Duration::ZERO))?;

    let peer = tokio::select! {
        biased;
        captured = peer_rx => captured.map_err(|_| {
            TestError::Msg("the connector never parked its request".to_owned())
        })?,
        result = &mut attempt => {
            return Err(TestError::Msg(format!(
                "the pair returned before the request was parked: {result:?}"
            )));
        }
    };
    let result = timeout(STEP_TIMEOUT, attempt)
        .await
        .map_err(|_| TestError::Msg("the pair never resolved".to_owned()))?;
    drop(peer);
    match result {
        Err(TestError::Client(error)) if error.to_string().contains(SENTINEL) => Ok(()),
        other => Err(TestError::Msg(format!(
            "expected the connector client error, got {other:?}"
        ))),
    }
}

/// Configure a client whose preamble callback always fails.
fn failing_preamble_builder(
    builder: WireframeClientBuilder<BincodeSerializer, (), ()>,
) -> WireframeClientBuilder<BincodeSerializer, (), ()> {
    builder
        .with_preamble(())
        .on_preamble_success(|_preamble: &(), _stream| {
            async move { Err(io::Error::other(PREAMBLE_SENTINEL)) }.boxed()
        })
}

/// A real preamble failure through the pair path keeps the client error.
#[tokio::test]
async fn public_path_preamble_failure_returns_the_client_error() -> TestResult {
    let listener = unused_listener()?;
    let addr = listener.local_addr()?;
    let result = start_pair(
        || -> WireframeApp { WireframeApp::default() },
        failing_preamble_builder,
        listener,
    )
    .await;
    wait_for_listener_release(addr).await?;
    match result {
        Err(TestError::Client(error)) if error.to_string().contains(PREAMBLE_SENTINEL) => Ok(()),
        other => Err(TestError::Msg(format!(
            "expected the preamble client error, got {other:?}"
        ))),
    }
}

/// Configure a client by panicking before returning a builder.
fn panicking_configuration(
    _builder: WireframeClientBuilder<BincodeSerializer, (), ()>,
) -> WireframeClientBuilder<BincodeSerializer, (), ()> {
    panic!("client configuration panic");
}

/// A panicking client configuration drains the server before resuming.
#[tokio::test]
async fn a_panicking_configuration_drains_the_server() -> TestResult {
    let listener = unused_listener()?;
    let addr = listener.local_addr()?;
    let attempt = AssertUnwindSafe(start_pair_with(
        PairStart {
            app_factory: || -> WireframeApp { WireframeApp::default() },
            listener,
            options: ServerHarnessOptions::default(),
        },
        panicking_configuration,
        |builder, ready| async move { Ok::<_, TestError>(builder.connect(ready).await?) },
    ));
    if attempt.catch_unwind().await.is_ok() {
        return Err(TestError::Msg(
            "a panicking configuration must resume its panic".to_owned(),
        ));
    }
    wait_for_listener_release(addr).await
}
