//! Projection and dual-failure coverage for the shared connector operation.
//!
//! The module is a child of `connector`, so it can drive the private
//! ready-handle operation with a real server and a bounded drain.

use std::{future::Ready, io, net::SocketAddr, panic::AssertUnwindSafe, sync::Arc, time::Duration};

use futures::{FutureExt, StreamExt, stream};
use proptest::prelude::*;
use rstest::rstest;
use tokio::{
    io::AsyncWriteExt,
    net::TcpStream,
    sync::{Notify, oneshot},
    time::timeout,
};
use tokio_util::codec::{Framed, LengthDelimitedCodec};
use wireframe::{
    app::{Envelope, ResponseHandler, WireframeApp},
    response::{FrameStream, Response},
    serializer::{BincodeSerializer, Serializer},
    server::WireframeServer,
};

use super::{ConnectFailure, connect_ready};
use crate::{
    ServerHarnessOptions,
    TestError,
    TestResult,
    encode_frame,
    spawn_wireframe_server,
    spawn_wireframe_server_with_options,
    wait_for_listener_release,
};

/// Connector failure used by the projection and network cases.
const SENTINEL: &str = "connector sentinel";
/// Shutdown failure text used by the projection cases.
const CLEANUP: &str = "cleanup sentinel";
/// Route whose handler parks its response between frames.
const PARKED_ROUTE: u32 = 71;
/// First parked frame payload.
const FIRST_FRAME: u8 = 11;
/// Second parked frame payload.
const SECOND_FRAME: u8 = 12;
/// Bound applied to the dual-failure drain.
const DRAIN_BOUND: Duration = Duration::from_millis(100);
/// Upper bound for one step that must complete.
const STEP_TIMEOUT: Duration = Duration::from_secs(5);

/// Application type served by the parked response.
type ParkedApp = WireframeApp<BincodeSerializer, (), Envelope>;
/// Client stream used to read parked length-delimited frames.
type ParkedPeer = Framed<TcpStream, LengthDelimitedCodec>;

/// Error variant a projection case exercises.
#[derive(Clone, Copy, Debug)]
enum PrimaryKind {
    /// Message-driven failure.
    Message,
    /// IO failure.
    Io,
}

impl PrimaryKind {
    /// Build a primary error of this kind carrying `text`.
    fn primary(self, text: &str) -> TestError {
        match self {
            Self::Message => TestError::Msg(text.to_owned()),
            Self::Io => TestError::Io(io::Error::other(text.to_owned())),
        }
    }

    /// Report whether `error` keeps this kind's variant.
    fn keeps(self, error: &TestError) -> bool {
        matches!(
            (self, error),
            (Self::Message, TestError::Msg(_)) | (Self::Io, TestError::Io(_))
        )
    }
}

#[rstest]
#[case::message(PrimaryKind::Message)]
#[case::io(PrimaryKind::Io)]
fn a_clean_drain_returns_the_primary_error_unchanged(#[case] kind: PrimaryKind) {
    let failure = ConnectFailure {
        primary: kind.primary(SENTINEL),
        shutdown: None,
    };
    let projected = failure.into_test_error();
    assert!(kind.keeps(&projected), "variant unchanged: {projected:?}");
    match &projected {
        TestError::Msg(message) => assert_eq!(message, SENTINEL, "message unchanged"),
        TestError::Io(error) => assert_eq!(error.to_string(), SENTINEL, "io unchanged"),
        other => panic!("unexpected projection: {other:?}"),
    }
}

#[rstest]
#[case(SENTINEL, CLEANUP)]
#[case("primary cause", "secondary cause")]
fn a_dual_failure_names_both_causes_in_order(#[case] primary: &str, #[case] secondary: &str) {
    let failure = ConnectFailure {
        primary: TestError::Msg(primary.to_owned()),
        shutdown: Some(TestError::Msg(secondary.to_owned())),
    };
    let TestError::Msg(message) = failure.into_test_error() else {
        panic!("a dual failure must project to a message");
    };
    let first = message.find(primary).expect("primary cause");
    let second = message.find(secondary).expect("shutdown cause");
    assert!(first < second, "primary first: {message}");
}

#[rstest]
#[case(false)]
#[case(true)]
fn the_pair_projection_keeps_the_primary_error(#[case] cleanup_failed: bool) {
    let failure = ConnectFailure {
        primary: TestError::Msg(SENTINEL.to_owned()),
        shutdown: cleanup_failed.then(|| TestError::Msg(CLEANUP.to_owned())),
    };
    match failure.into_primary() {
        TestError::Msg(message) => assert_eq!(message, SENTINEL, "pair error kept"),
        other => panic!("unexpected projection: {other:?}"),
    }
}

/// Prefix the combined error gives the connector cause.
const CONNECTOR_PREFIX: &str = "connector failed: ";
/// Marker the combined error uses for the shutdown cause.
const SHUTDOWN_MARKER: &str = "; server shutdown also failed: ";

/// Strategy for two non-empty messages where neither contains the other.
fn disjoint_causes() -> impl Strategy<Value = (String, String)> { ("[a-m]{1,12}", "[n-z]{1,12}") }

proptest! {
    /// A dual failure names arbitrary disjoint causes in order.
    #[test]
    fn a_dual_failure_orders_arbitrary_disjoint_causes(
        (primary, secondary) in disjoint_causes(),
    ) {
        let failure = ConnectFailure {
            primary: TestError::Msg(primary.clone()),
            shutdown: Some(TestError::Msg(secondary.clone())),
        };
        let TestError::Msg(message) = failure.into_test_error() else {
            return Err(TestCaseError::fail(
                "a dual failure must project to a message",
            ));
        };
        let cause = message.get(CONNECTOR_PREFIX.len()..);
        prop_assert!(cause.is_some_and(|rest| rest.starts_with(&primary)));
        let shutdown_cause = message
            .find(SHUTDOWN_MARKER)
            .and_then(|at| message.get(at + SHUTDOWN_MARKER.len()..));
        prop_assert_eq!(shutdown_cause, Some(secondary.as_str()));
    }

    /// A clean drain preserves arbitrary primary errors in both projections.
    #[test]
    fn a_clean_drain_preserves_arbitrary_primary_errors(
        message in "[a-z]{1,16}",
        is_io in any::<bool>(),
    ) {
        let primary = || {
            if is_io {
                TestError::Io(io::Error::other(message.clone()))
            } else {
                TestError::Msg(message.clone())
            }
        };
        let projected = ConnectFailure {
            primary: primary(),
            shutdown: None,
        }
        .into_test_error();
        let kept = ConnectFailure {
            primary: primary(),
            shutdown: None,
        }
        .into_primary();
        match (&projected, &kept) {
            (TestError::Msg(first), TestError::Msg(second)) => {
                prop_assert_eq!(first, &message);
                prop_assert_eq!(second, &message);
                prop_assert!(!is_io);
            }
            (TestError::Io(first), TestError::Io(second)) => {
                prop_assert_eq!(first.to_string(), message.clone());
                prop_assert_eq!(second.to_string(), message.clone());
                prop_assert!(is_io);
            }
            _ => prop_assert!(false, "the projection changed the variant"),
        }
    }
}

/// Build an application whose route parks its response between frames.
fn parked_app(release: Arc<Notify>) -> TestResult<ParkedApp> {
    let handler: ResponseHandler<Envelope> = Arc::new(move |_request: &Envelope, _| {
        let handler_release = Arc::clone(&release);
        Box::pin(async move { Response::Stream(parked_stream(handler_release)) })
    });
    Ok(ParkedApp::default().route_response(PARKED_ROUTE, handler)?)
}

/// Build a two-frame response that waits for `release` between its frames.
fn parked_stream(release: Arc<Notify>) -> FrameStream<Envelope, ()> {
    Box::pin(stream::unfold(0_u8, move |stage| {
        let stream_release = Arc::clone(&release);
        async move {
            match stage {
                0 => Some((Ok(Envelope::new(PARKED_ROUTE, None, vec![FIRST_FRAME])), 1)),
                1 => {
                    stream_release.notified().await;
                    Some((Ok(Envelope::new(PARKED_ROUTE, None, vec![SECOND_FRAME])), 2))
                }
                _ => None,
            }
        }
    }))
}

/// Encode one request for the parked route.
fn request_bytes() -> TestResult<Vec<u8>> {
    let encoded = BincodeSerializer.serialize(&Envelope::new(PARKED_ROUTE, Some(7), Vec::new()))?;
    let mut codec = ParkedApp::default().length_codec();
    Ok(encode_frame(&mut codec, encoded)?)
}

/// Read the first parked frame, hand the peer to the driver, then fail.
async fn parked_connector(
    addr: SocketAddr,
    request: &[u8],
    peer_tx: oneshot::Sender<ParkedPeer>,
    proceed: oneshot::Receiver<()>,
) -> TestResult<()> {
    let mut peer = Framed::new(TcpStream::connect(addr).await?, LengthDelimitedCodec::new());
    peer.get_mut().write_all(request).await?;
    let frame = timeout(STEP_TIMEOUT, peer.next())
        .await
        .map_err(|_| TestError::Msg("the parked response produced no frame".to_owned()))?
        .transpose()?
        .ok_or_else(|| TestError::Msg("the connection ended before its frame".to_owned()))?;
    if frame.is_empty() {
        return Err(TestError::Msg("the first frame was empty".to_owned()));
    }
    drop(peer_tx.send(peer));
    drop(proceed.await);
    Err(TestError::Io(io::Error::other(SENTINEL)))
}

/// Inspect both causes and the combined message a dual failure reports.
fn assert_dual_failure(failure: ConnectFailure) -> TestResult {
    let shutdown_text = recorded_shutdown(&failure)?;
    assert_sentinel(&failure.primary)?;
    assert_timed_out(failure.shutdown.as_ref())?;
    assert_cause_order(failure.into_test_error(), &shutdown_text)
}

/// Return the shutdown cause's diagnostic, requiring its presence.
fn recorded_shutdown(failure: &ConnectFailure) -> TestResult<String> {
    failure
        .shutdown
        .as_ref()
        .map(ToString::to_string)
        .ok_or_else(|| TestError::Msg("the bounded drain must fail".to_owned()))
}

/// Require the primary cause to be the connector sentinel.
fn assert_sentinel(primary: &TestError) -> TestResult {
    match primary {
        TestError::Io(error) if error.to_string() == SENTINEL => Ok(()),
        other => Err(TestError::Msg(format!(
            "expected the sentinel, got {other:?}"
        ))),
    }
}

/// Require the drain to have reported its bound elapsing.
fn assert_timed_out(shutdown: Option<&TestError>) -> TestResult {
    if matches!(shutdown, Some(TestError::Timeout(_))) {
        return Ok(());
    }
    Err(TestError::Msg(format!(
        "expected the drain bound to elapse, got {shutdown:?}"
    )))
}

/// Require the combined message to name the primary cause first.
fn assert_cause_order(projected: TestError, shutdown_text: &str) -> TestResult {
    let message = match projected {
        TestError::Msg(message) => message,
        other => {
            return Err(TestError::Msg(format!(
                "expected a combined message, got {other:?}"
            )));
        }
    };
    let primary_at = find_cause(&message, SENTINEL)?;
    let shutdown_at = find_cause(&message, shutdown_text)?;
    ordered(primary_at, shutdown_at, &message)
}

/// Locate one cause in a combined diagnostic.
fn find_cause(message: &str, cause: &str) -> TestResult<usize> {
    message
        .find(cause)
        .ok_or_else(|| TestError::Msg(format!("missing cause: {cause}")))
}

/// Require the primary cause to appear before the shutdown cause.
fn ordered(primary_at: usize, shutdown_at: usize, message: &str) -> TestResult {
    if primary_at < shutdown_at {
        return Ok(());
    }
    Err(TestError::Msg(format!(
        "primary must come first: {message}"
    )))
}

/// Release the parked handler, read its second frame, and close the peer.
async fn finish_parked_peer(mut peer: ParkedPeer, release: &Notify) -> TestResult {
    release.notify_one();
    let frame = timeout(STEP_TIMEOUT, peer.next())
        .await
        .map_err(|_| TestError::Msg("the parked response never completed".to_owned()))?
        .transpose()?
        .ok_or_else(|| TestError::Msg("the connection ended early".to_owned()))?;
    if frame.is_empty() {
        return Err(TestError::Msg("the second frame was empty".to_owned()));
    }
    Ok(())
}

#[tokio::test]
async fn a_timed_out_drain_reports_both_causes() -> TestResult {
    let release = Arc::new(Notify::new());
    let server = WireframeServer::from_app(parked_app(Arc::clone(&release))?).workers(1);
    let options = ServerHarnessOptions::default()
        .with_readiness_timeout(Some(STEP_TIMEOUT))
        .with_shutdown_timeout(Some(DRAIN_BOUND));
    let handle = spawn_wireframe_server_with_options(server, None, options).await?;
    let addr = handle.local_addr();
    let request = request_bytes()?;
    let (peer_tx, peer_rx) = oneshot::channel();
    let (proceed_tx, proceed_rx) = oneshot::channel();
    let mut connection = Box::pin(connect_ready(handle, move |ready| async move {
        parked_connector(ready, &request, peer_tx, proceed_rx).await
    }));

    let peer = tokio::select! {
        result = &mut connection => {
            drop(result);
            return Err(TestError::Msg(
                "the operation resolved before its peer was captured".to_owned(),
            ));
        }
        captured = peer_rx => captured
            .map_err(|_| TestError::Msg("the connector captured no peer".to_owned()))?,
    };
    drop(proceed_tx);

    let failure = timeout(STEP_TIMEOUT, connection)
        .await
        .map_err(|_| TestError::Msg("the dual failure never resolved".to_owned()))?
        .err()
        .ok_or_else(|| TestError::Msg("the connector must fail".to_owned()))?;
    assert_dual_failure(failure)?;
    finish_parked_peer(peer, &release).await?;
    wait_for_listener_release(addr).await
}

/// Panic synchronously before returning the connector's future.
fn panic_connector(_addr: SocketAddr) -> Ready<TestResult<()>> {
    panic!("connector panic");
}

/// A connector that panics while being called still drains the server.
#[tokio::test]
async fn a_panic_connector_drains_the_server() -> TestResult {
    let server = WireframeServer::new(|| -> ParkedApp { ParkedApp::default() }).workers(1);
    let handle = spawn_wireframe_server(server).await?;
    let addr = handle.local_addr();
    let outcome = AssertUnwindSafe(connect_ready(handle, panic_connector))
        .catch_unwind()
        .await;
    if outcome.is_ok() {
        return Err("a panicking connector must resume its panic".into());
    }
    wait_for_listener_release(addr).await
}
