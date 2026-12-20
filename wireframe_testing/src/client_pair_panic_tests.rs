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
use tokio::{
    io::AsyncWriteExt,
    net::TcpStream,
    sync::Notify,
    time::{Instant, timeout},
};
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

/// Gate holding the connection teardown until the test has observed the
/// configuration panic waiting for it.
struct TeardownGate {
    /// Signalled when the teardown callback has started.
    started: Arc<Notify>,
    /// Released by the test to let the teardown callback finish.
    release: Arc<Notify>,
    /// Number of teardowns that finished.
    count: Arc<AtomicUsize>,
}

/// Build a held application whose teardown waits on `gate` before counting.
fn gated_app(
    started: SyncSender<()>,
    release: Arc<Notify>,
    gate: &TeardownGate,
) -> TestResult<WireframeApp> {
    let teardown_started = Arc::clone(&gate.started);
    let teardown_release = Arc::clone(&gate.release);
    let teardown_count = Arc::clone(&gate.count);
    Ok(WireframeApp::<BincodeSerializer, (), Envelope>::default()
        .route(HELD_ROUTE, gated_handler(started, release))?
        .on_connection_setup(|_| async {})?
        .on_connection_teardown(move |()| {
            let teardown_entered = Arc::clone(&teardown_started);
            let teardown_gate = Arc::clone(&teardown_release);
            let count = Arc::clone(&teardown_count);
            async move {
                teardown_entered.notify_one();
                teardown_gate.notified().await;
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
    let teardown_started = Arc::new(Notify::new());
    let teardown_release = Arc::new(Notify::new());
    let (started_tx, started_rx) = sync_channel(1);
    let client_task = tokio::spawn(hold_request(addr, request, Arc::clone(&close_peer)));
    let panicked = Arc::new(AtomicBool::new(false));
    let pair_attempt = AssertUnwindSafe(start_pair_with(
        PairStart {
            app_factory: {
                let app_release = Arc::clone(&handler_release);
                let gate_started = Arc::clone(&teardown_started);
                let gate_release = Arc::clone(&teardown_release);
                let teardown_counter = Arc::clone(&teardowns);
                move || {
                    gated_app(
                        started_tx.clone(),
                        Arc::clone(&app_release),
                        &TeardownGate {
                            started: Arc::clone(&gate_started),
                            release: Arc::clone(&gate_release),
                            count: Arc::clone(&teardown_counter),
                        },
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
    let teardown_result = timeout(STEP_TIMEOUT, teardown_started.notified())
        .await
        .map_err(|_| TestError::Msg("the connection teardown never started".to_owned()));
    // The teardown gate is still held, so the attempt must remain pending even
    // after the handler and peer are released.
    let during_teardown = AssertUnwindSafe(assert_stays_pending(attempt.as_mut()))
        .catch_unwind()
        .await;
    // Release teardown before awaiting the attempt so a failure here cannot
    // leave the server drain blocked forever.
    teardown_release.notify_one();
    let outcome = timeout(STEP_TIMEOUT, attempt)
        .await
        .map_err(|_| TestError::Msg("the panicking configuration never resolved".to_owned()))?;
    // Sample teardown before awaiting the client task, which could otherwise
    // let a late teardown pass the count assertion.
    let observed_teardowns = teardowns.load(Ordering::SeqCst);
    let client_result = timeout(STEP_TIMEOUT, client_task)
        .await
        .map_err(|_| TestError::Msg("the held request task never finished".to_owned()))??;
    settle_probe(held)?;
    teardown_result?;
    settle_probe(during_teardown)?;
    client_result?;
    assert_panic_resumed_after_drain(outcome, observed_teardowns).await?;
    wait_for_listener_release(addr).await
}

/// Drive `attempt` until the configuration has panicked, requiring cleanup to
/// remain pending while the held connection is still open.
async fn wait_until_panicking<F, T>(mut attempt: Pin<&mut F>, panicked: &AtomicBool) -> TestResult
where
    F: Future<Output = Result<T, Box<dyn std::any::Any + Send>>>,
{
    let deadline = Instant::now() + STEP_TIMEOUT;
    loop {
        if poll!(attempt.as_mut()).is_ready() {
            return Err(TestError::Msg(
                "the panic must wait for the drain".to_owned(),
            ));
        }
        if panicked.load(Ordering::SeqCst) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(TestError::Msg(
                "the configuration panic did not start within the step timeout".to_owned(),
            ));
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

/// Propagate a caught probe's error or panic once cleanup has finished.
fn settle_probe(probe: Result<TestResult<()>, Box<dyn std::any::Any + Send>>) -> TestResult<()> {
    match probe {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(error),
        Err(payload) => resume_unwind(payload),
    }
}

/// Assert the configuration's panic resumed after one teardown completed.
async fn assert_panic_resumed_after_drain(
    outcome: Result<TestResult<WireframePair>, Box<dyn std::any::Any + Send>>,
    observed_teardowns: usize,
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
    if observed_teardowns != 1 {
        return Err(TestError::Msg(format!(
            "the drain must finish one teardown before the panic resumes, saw {observed_teardowns}"
        )));
    }
    Ok(())
}
