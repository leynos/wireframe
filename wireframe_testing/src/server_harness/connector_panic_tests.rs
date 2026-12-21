//! Regression coverage that a panicking connector drains the server first.

use std::{
    future::{Future, Ready},
    net::SocketAddr,
    panic::{AssertUnwindSafe, resume_unwind},
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use futures::{FutureExt, StreamExt, poll};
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
#[tokio::test]
async fn a_panic_connector_drains_the_server() -> TestResult {
    let release = Arc::new(Notify::new());
    let teardowns = Arc::new(AtomicUsize::new(0));
    let server = WireframeServer::new({
        let handler_release = Arc::clone(&release);
        let teardown_count = Arc::clone(&teardowns);
        move || parked_app_with_teardown(Arc::clone(&handler_release), Arc::clone(&teardown_count))
    })
    .workers(1);
    let request = request_bytes()?;
    let options = ServerHarnessOptions::default().with_shutdown_timeout(None);
    let handle = spawn_wireframe_server_with_options(server, None, options).await?;
    let addr = handle.local_addr();
    let (server_handle, peer) = open_parked_peer(handle, &request, &release).await?;

    let mut attempt = std::pin::pin!(
        AssertUnwindSafe(connect_ready(server_handle, panic_connector)).catch_unwind()
    );
    let held = AssertUnwindSafe(assert_holds_drain(attempt.as_mut()))
        .catch_unwind()
        .await;
    release.notify_one();
    drop(peer);
    let (outcome, watchdog) =
        super::drain_tests::await_retaining(attempt.as_mut(), STEP_TIMEOUT, || {
            release.notify_one();
        })
        .await;
    let panic_result: TestResult = match outcome {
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
    };
    let observed_teardowns = teardowns.load(Ordering::SeqCst);
    let listener_cleanup = wait_for_listener_release(addr).await;
    watchdog?;
    match held {
        Ok(Ok(())) => {}
        Ok(Err(error)) => return Err(error),
        Err(payload) => resume_unwind(payload),
    }
    panic_result?;
    if observed_teardowns != 1 {
        return Err(format!(
            "the drain must finish one teardown before the panic resumes, saw {observed_teardowns}"
        )
        .into());
    }
    listener_cleanup
}

/// Require the caught attempt to stay pending until the held peer is released.
async fn assert_holds_drain<F, T>(mut attempt: Pin<&mut F>) -> TestResult
where
    F: Future<Output = Result<T, Box<dyn std::any::Any + Send>>>,
{
    if poll!(attempt.as_mut()).is_ready() {
        return Err(TestError::Msg(
            "the panic must wait for the drain".to_owned(),
        ));
    }
    for _ in 0..3 {
        tokio::task::yield_now().await;
        if poll!(attempt.as_mut()).is_ready() {
            return Err(TestError::Msg(
                "the panic must wait for the drain".to_owned(),
            ));
        }
    }
    Ok(())
}
