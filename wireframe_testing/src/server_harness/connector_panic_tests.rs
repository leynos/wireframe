//! Regression coverage that a panicking connector drains the server first.

use std::{
    future::{Future, Ready},
    net::SocketAddr,
    panic::AssertUnwindSafe,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use futures::{FutureExt, StreamExt, poll};
use rstest::rstest;
use tokio::{io::AsyncWriteExt, net::TcpStream, sync::Notify, time::timeout};
use tokio_util::codec::{Framed, LengthDelimitedCodec};
use wireframe::server::WireframeServer;

use super::{super::connect_ready, ParkedApp, parked_app, request_bytes};
use crate::{
    RunningWireframeServer,
    ServerHarnessOptions,
    TestError,
    TestResult,
    spawn_wireframe_server_with_options,
    wait_for_listener_release,
};

/// Upper bound for one step that must complete.
const STEP_TIMEOUT: Duration = Duration::from_secs(5);

/// Build a parked application whose teardown increments `teardowns`.
fn parked_app_with_teardown(
    release: Arc<Notify>,
    teardowns: Arc<AtomicUsize>,
) -> TestResult<ParkedApp> {
    Ok(parked_app(release)?
        .on_connection_setup(|_| async {})?
        .on_connection_teardown(move |()| {
            let count = Arc::clone(&teardowns);
            async move {
                count.fetch_add(1, Ordering::SeqCst);
            }
        })?)
}

/// Panic synchronously before returning the connector's future.
fn panic_connector(_addr: SocketAddr) -> Ready<TestResult<()>> {
    panic!("connector panic");
}

/// Connect a peer, park one response frame on it, and shut down on failure.
async fn open_parked_peer(
    mut handle: RunningWireframeServer,
    request: &[u8],
    release: &Notify,
) -> TestResult<(
    RunningWireframeServer,
    Framed<TcpStream, LengthDelimitedCodec>,
)> {
    match connect_parked_peer(handle.local_addr(), request).await {
        Ok(peer) => Ok((handle, peer)),
        Err(error) => {
            release.notify_one();
            let _cleanup = handle.shutdown().await;
            Err(error)
        }
    }
}

/// Connect and read the first parked frame, returning the open peer.
async fn connect_parked_peer(
    addr: SocketAddr,
    request: &[u8],
) -> TestResult<Framed<TcpStream, LengthDelimitedCodec>> {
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
    Ok(peer)
}

/// A connector that panics while being called still drains the server.
#[rstest]
#[case::panicking_connector(false)]
#[case::unexpected_early_success(true)]
#[test]
fn a_panic_connector_drains_the_server(#[case] early_success: bool) -> TestResult {
    super::test_runtime::run(
        async move {
            let release = Arc::new(Notify::new());
            let teardowns = Arc::new(AtomicUsize::new(0));
            let server = WireframeServer::new({
                let handler_release = Arc::clone(&release);
                let teardown_count = Arc::clone(&teardowns);
                move || {
                    parked_app_with_teardown(
                        Arc::clone(&handler_release),
                        Arc::clone(&teardown_count),
                    )
                }
            })
            .workers(1);
            let request = request_bytes()?;
            let options = ServerHarnessOptions::default().with_shutdown_timeout(None);
            let handle = spawn_wireframe_server_with_options(server, None, options).await?;
            let addr = handle.local_addr();
            let (server_handle, peer) = open_parked_peer(handle, &request, &release).await?;

            let mut attempt = std::pin::pin!(
                AssertUnwindSafe(connect_ready(server_handle, move |ready| {
                    if early_success {
                        std::future::ready(Ok(()))
                    } else {
                        panic_connector(ready)
                    }
                }))
                .catch_unwind()
            );
            let result = settle_panic_attempt(attempt.as_mut(), || {
                release.notify_one();
                drop(peer);
            })
            .await;
            let observed_teardowns = teardowns.load(Ordering::SeqCst);
            let listener_cleanup = wait_for_listener_release(addr).await;
            if early_success {
                let error =
                    result.expect_err("an early success must fail the held-drain assertion");
                if error.to_string() != "the panic must wait for the drain" {
                    return Err(
                        format!("expected the held-drain assertion error, got {error}").into(),
                    );
                }
            } else {
                result?;
            }
            if observed_teardowns != 1 {
                return Err(format!(
                    concat!(
                        "the drain must finish one teardown before the panic resumes, ",
                        "saw {}"
                    ),
                    observed_teardowns
                )
                .into());
            }
            listener_cleanup
        },
        STEP_TIMEOUT * 2,
    )?
}

/// Result retained when the caught connector attempt resolves.
type PanicOutcome = Result<
    Result<(RunningWireframeServer, ()), super::super::ConnectFailure>,
    Box<dyn std::any::Any + Send>,
>;

/// Release the peer and settle either an early result or the still-pending attempt.
async fn settle_panic_attempt<F>(mut attempt: Pin<&mut F>, release: impl FnOnce()) -> TestResult
where
    F: Future<Output = PanicOutcome>,
{
    let early = observe_held_drain(attempt.as_mut()).await;
    release();
    let (outcome, held) = match early {
        Some(outcome) => (outcome, Err("the panic must wait for the drain".into())),
        None => super::drain_tests::await_retaining(attempt, STEP_TIMEOUT, || {}).await,
    };
    let cleanup = settle_panic_outcome(outcome).await;
    held?;
    cleanup
}

/// Observe a held drain while retaining every early-ready outcome.
async fn observe_held_drain<F: Future>(mut attempt: Pin<&mut F>) -> Option<F::Output> {
    if let std::task::Poll::Ready(outcome) = poll!(attempt.as_mut()) {
        return Some(outcome);
    }
    for _ in 0..3 {
        tokio::task::yield_now().await;
        if let std::task::Poll::Ready(outcome) = poll!(attempt.as_mut()) {
            return Some(outcome);
        }
    }
    None
}

/// Await shutdown of an unexpected server before reporting its assertion error.
async fn settle_panic_outcome(outcome: PanicOutcome) -> TestResult {
    match outcome {
        Err(_payload) => Ok(()),
        Ok(Ok((mut unexpected_server, ()))) => {
            let _cleanup = unexpected_server.shutdown().await;
            Err("a panicking connector must resume its panic".into())
        }
        Ok(Err(failure)) => Err(format!(
            "a panicking connector must resume its panic, got {}",
            failure.into_test_error()
        )
        .into()),
    }
}
