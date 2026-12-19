//! Panic-drain coverage for the pair harness.
//!
//! A client configuration panic must wait for an in-flight connection drain
//! before resuming the panic, rather than dropping the server task guard.

use std::{
    future::Future,
    net::SocketAddr,
    panic::{AssertUnwindSafe, resume_unwind},
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{Receiver, SyncSender, sync_channel},
    },
};

use futures::{FutureExt, poll};
use tokio::{io::AsyncWriteExt, net::TcpStream, sync::Notify, time::timeout};
use wireframe::{
    app::{Envelope, Handler, WireframeApp},
    client::WireframeClientBuilder,
    serializer::BincodeSerializer,
};

use super::{HELD_ROUTE, PairStart, STEP_TIMEOUT, WireframePair, build_request, start_pair_with};
use crate::{
    ServerHarnessOptions,
    TestError,
    TestResult,
    integration_helpers::unused_listener,
    wait_for_listener_release,
};

/// Wait for the held handler to start, record the approaching panic, then
/// panic.
fn panicking_configuration_after(
    started: Receiver<()>,
    panicked: Arc<AtomicBool>,
) -> impl FnOnce(
    WireframeClientBuilder<BincodeSerializer, (), ()>,
) -> WireframeClientBuilder<BincodeSerializer, (), ()> {
    move |_builder| {
        assert!(
            started.recv_timeout(STEP_TIMEOUT).is_ok(),
            "the held handler never started before the configuration panicked"
        );
        panicked.store(true, Ordering::SeqCst);
        panic!("client configuration panic");
    }
}

/// Handler that signals its start and then waits for release.
fn gated_handler(started: SyncSender<()>, release: Arc<Notify>) -> Handler<Envelope> {
    Arc::new(move |_request: &Envelope, _| {
        let release_signal = Arc::clone(&release);
        let started_signal = started.clone();
        Box::pin(async move {
            if started_signal.send(()).is_err() {
                return;
            }
            release_signal.notified().await;
        })
    })
}

/// Build a held application whose teardown increments `teardowns`.
fn gated_app(
    started: SyncSender<()>,
    release: Arc<Notify>,
    teardowns: Arc<AtomicUsize>,
) -> TestResult<WireframeApp> {
    Ok(WireframeApp::<BincodeSerializer, (), Envelope>::default()
        .route(HELD_ROUTE, gated_handler(started, release))?
        .on_connection_setup(|_| async {})?
        .on_connection_teardown(move |()| {
            let count = Arc::clone(&teardowns);
            async move {
                count.fetch_add(1, Ordering::SeqCst);
            }
        })?)
}

/// Connect and send one request, keeping the connection open until released.
async fn hold_request(
    addr: SocketAddr,
    request: Vec<u8>,
    close_peer: Arc<Notify>,
) -> TestResult<()> {
    let mut peer = TcpStream::connect(addr).await?;
    peer.write_all(&request).await?;
    close_peer.notified().await;
    drop(peer);
    Ok(())
}

/// A panicking client configuration drains the server before resuming.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_panicking_configuration_drains_the_server() -> TestResult {
    let listener = unused_listener()?;
    let addr = listener.local_addr()?;
    let request = build_request()?;
    let handler_release = Arc::new(Notify::new());
    let close_peer = Arc::new(Notify::new());
    let teardowns = Arc::new(AtomicUsize::new(0));
    let (started_tx, started_rx) = sync_channel(1);
    let client_task = tokio::spawn(hold_request(addr, request, Arc::clone(&close_peer)));
    let panicked = Arc::new(AtomicBool::new(false));
    let pair_attempt = AssertUnwindSafe(start_pair_with(
        PairStart {
            app_factory: {
                let app_release = Arc::clone(&handler_release);
                let teardown_counter = Arc::clone(&teardowns);
                move || {
                    gated_app(
                        started_tx.clone(),
                        Arc::clone(&app_release),
                        Arc::clone(&teardown_counter),
                    )
                }
            },
            listener,
            options: ServerHarnessOptions::default().with_shutdown_timeout(None),
        },
        panicking_configuration_after(started_rx, Arc::clone(&panicked)),
        |builder, ready| async move { Ok::<_, TestError>(builder.connect(ready).await?) },
    ));
    let mut attempt = Box::pin(pair_attempt.catch_unwind());
    let held = AssertUnwindSafe(async {
        wait_until_panicking(attempt.as_mut(), &panicked).await?;
        // Keep the request parked while cleanup is expected to be waiting.
        assert_stays_pending(attempt.as_mut()).await
    })
    .catch_unwind()
    .await;
    handler_release.notify_one();
    close_peer.notify_one();
    let outcome = timeout(STEP_TIMEOUT, attempt)
        .await
        .map_err(|_| TestError::Msg("the panicking configuration never resolved".to_owned()))?;
    let client_result = timeout(STEP_TIMEOUT, client_task)
        .await
        .map_err(|_| TestError::Msg("the held request task never finished".to_owned()))??;
    client_result?;
    match held {
        Ok(Ok(())) => {}
        Ok(Err(error)) => return Err(error),
        Err(payload) => resume_unwind(payload),
    }
    assert_panic_resumed_after_drain(outcome, &teardowns).await?;
    wait_for_listener_release(addr).await
}

/// Drive `attempt` until the configuration has panicked, requiring cleanup to
/// remain pending while the held connection is still open.
async fn wait_until_panicking<F, T>(mut attempt: Pin<&mut F>, panicked: &AtomicBool) -> TestResult
where
    F: Future<Output = Result<T, Box<dyn std::any::Any + Send>>>,
{
    loop {
        if poll!(attempt.as_mut()).is_ready() {
            return Err(TestError::Msg(
                "the panic must wait for the drain".to_owned(),
            ));
        }
        if panicked.load(Ordering::SeqCst) {
            return Ok(());
        }
        tokio::task::yield_now().await;
    }
}

/// Require cleanup to stay pending across a few scheduler turns.
async fn assert_stays_pending<F, T>(mut attempt: Pin<&mut F>) -> TestResult
where
    F: Future<Output = Result<T, Box<dyn std::any::Any + Send>>>,
{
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

/// Assert the configuration's panic resumed after one teardown completed.
async fn assert_panic_resumed_after_drain(
    outcome: Result<TestResult<WireframePair>, Box<dyn std::any::Any + Send>>,
    teardowns: &AtomicUsize,
) -> TestResult<()> {
    match outcome {
        Err(_payload) => {}
        Ok(Ok(mut pair)) => {
            let _cleanup = pair.shutdown().await;
            return Err(TestError::Msg(
                "a panicking configuration must resume its panic".to_owned(),
            ));
        }
        Ok(Err(error)) => {
            return Err(TestError::Msg(format!(
                "a panicking configuration must resume its panic, got {error}"
            )));
        }
    }
    let observed_teardowns = teardowns.load(Ordering::SeqCst);
    if observed_teardowns != 1 {
        return Err(TestError::Msg(format!(
            "the drain must finish one teardown before the panic resumes, saw {observed_teardowns}"
        )));
    }
    Ok(())
}
