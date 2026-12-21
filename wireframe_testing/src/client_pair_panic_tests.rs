//! Panic-drain coverage for the pair harness.
//!
//! A client configuration panic must wait for an in-flight connection drain
//! before resuming the panic, rather than dropping the server task guard.

use std::{
    future::Future,
    net::SocketAddr,
    panic::{AssertUnwindSafe, resume_unwind},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{Receiver, SyncSender, sync_channel},
    },
};

use futures::FutureExt;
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
    test_helpers::{JoinOutcome, ServerTaskGuard},
};

use super::{HELD_ROUTE, PairStart, STEP_TIMEOUT, WireframePair, build_request, start_pair_with};
use crate::{
    ServerHarnessOptions,
    TestError,
    TestResult,
    integration_helpers::unused_listener,
    test_attempt::{Attempt, test_runtime},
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
#[derive(Clone)]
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

/// Keep the application's gates owned by the pair startup factory.
fn parked_pair_start(
    listener: std::net::TcpListener,
    started: SyncSender<()>,
    release: Arc<Notify>,
    gate: TeardownGate,
) -> PairStart<impl Fn() -> TestResult<WireframeApp> + Clone> {
    PairStart {
        app_factory: move || gated_app(started.clone(), Arc::clone(&release), &gate),
        listener,
        options: ServerHarnessOptions::default().with_shutdown_timeout(None),
    }
}

/// A panicking client configuration drains the server before resuming.
#[test]
fn a_panicking_configuration_drains_the_server() -> TestResult {
    test_runtime::run_multi(panicking_configuration_case(), STEP_TIMEOUT * 4)?
}

/// Exercise held request and teardown gates inside the supervised runtime.
async fn panicking_configuration_case() -> TestResult {
    let listener = unused_listener()?;
    let addr = listener.local_addr()?;
    let request = build_request()?;
    let handler_release = Arc::new(Notify::new());
    let close_peer = Arc::new(Notify::new());
    let teardowns = Arc::new(AtomicUsize::new(0));
    let teardown_started = Arc::new(Notify::new());
    let teardown_release = Arc::new(Notify::new());
    let (started_tx, started_rx) = sync_channel(1);
    let client_task = ServerTaskGuard::new(tokio::spawn(hold_request(
        addr,
        request,
        Arc::clone(&close_peer),
    )));
    let panicked = Arc::new(AtomicBool::new(false));
    let pair_attempt = AssertUnwindSafe(start_pair_with(
        parked_pair_start(
            listener,
            started_tx,
            Arc::clone(&handler_release),
            TeardownGate {
                started: Arc::clone(&teardown_started),
                release: Arc::clone(&teardown_release),
                count: Arc::clone(&teardowns),
            },
        ),
        panicking_configuration_after(started_rx, Arc::clone(&panicked)),
        |builder, ready| async move { Ok::<_, TestError>(builder.connect(ready).await?) },
    ));
    let mut attempt = Attempt::new(pair_attempt.catch_unwind());
    let held = AssertUnwindSafe(probe_parked_request(&mut attempt, &panicked))
        .catch_unwind()
        .await;
    handler_release.notify_one();
    close_peer.notify_one();
    let teardown_result = timeout(STEP_TIMEOUT, teardown_started.notified())
        .await
        .map_err(|_| TestError::Msg("the connection teardown never started".to_owned()));
    // The teardown gate is still held, so the attempt must remain pending even
    // after the handler and peer are released.
    let during_teardown = AssertUnwindSafe(assert_stays_pending(&mut attempt))
        .catch_unwind()
        .await;
    // Release teardown before awaiting the attempt so a failure here cannot
    // leave the server drain blocked forever.
    teardown_release.notify_one();
    let (outcome, watchdog) = attempt
        .finish(STEP_TIMEOUT, || {
            release_pair_gates(&handler_release, &close_peer, &teardown_release);
        })
        .await;
    // Sample teardown before awaiting the client task, which could otherwise
    // let a late teardown pass the count assertion.
    let observed_teardowns = teardowns.load(Ordering::SeqCst);
    let pair_result = assert_panic_resumed_after_drain(outcome, observed_teardowns).await;
    let client_result = finish_held_request(client_task).await;
    let listener_result = wait_for_listener_release(addr).await;
    watchdog?;
    settle_probe(held)?;
    teardown_result?;
    settle_probe(during_teardown)?;
    client_result.and(pair_result).and(listener_result)
}

/// Keep the request parked while cleanup is expected to be waiting.
async fn probe_parked_request<F, T>(attempt: &mut Attempt<F>, panicked: &AtomicBool) -> TestResult
where
    F: Future<Output = Result<T, Box<dyn std::any::Any + Send>>>,
{
    wait_until_panicking(attempt, panicked).await?;
    assert_stays_pending(attempt).await
}

/// Preserve request failures while enforcing the client task's join deadline.
async fn finish_held_request(client_task: ServerTaskGuard<TestResult<()>>) -> TestResult {
    match client_task.join_within(STEP_TIMEOUT).await {
        JoinOutcome::Finished(result) => result,
        JoinOutcome::Failed(error) => Err(error.into()),
        JoinOutcome::TimedOut => Err("the held request task never finished".into()),
    }
}

/// Release every gate so a failing probe cannot hold cooperative cleanup open.
fn release_pair_gates(handler: &Notify, peer: &Notify, teardown: &Notify) {
    handler.notify_one();
    peer.notify_one();
    teardown.notify_one();
}

/// Drive `attempt` until the configuration has panicked, requiring cleanup to
/// remain pending while the held connection is still open.
async fn wait_until_panicking<F, T>(attempt: &mut Attempt<F>, panicked: &AtomicBool) -> TestResult
where
    F: Future<Output = Result<T, Box<dyn std::any::Any + Send>>>,
{
    let deadline = Instant::now() + STEP_TIMEOUT;
    loop {
        if attempt.poll_ready().await {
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
async fn assert_stays_pending<F, T>(attempt: &mut Attempt<F>) -> TestResult
where
    F: Future<Output = Result<T, Box<dyn std::any::Any + Send>>>,
{
    for _ in 0..3 {
        tokio::task::yield_now().await;
        if attempt.poll_ready().await {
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

/// Both probes retain an early pair until shutdown precedes their errors.
#[test]
fn an_early_pair_is_shutdown_before_probe_errors_are_reported() -> TestResult {
    test_runtime::run(
        async move {
            let pair = crate::client_pair::spawn_wireframe_pair(
                || -> WireframeApp { WireframeApp::default() },
                |builder| builder,
            )
            .await?;
            let addr = pair.local_addr();
            let mut attempt =
                Attempt::new(async { Ok::<_, Box<dyn std::any::Any + Send>>(Ok(pair)) });
            let before_panic = wait_until_panicking(&mut attempt, &AtomicBool::new(true)).await;
            let held = assert_stays_pending(&mut attempt).await;
            let (outcome, watchdog) = attempt.finish(STEP_TIMEOUT, || {}).await;
            let settled = assert_panic_resumed_after_drain(outcome, 0).await;
            let listener_probe = std::net::TcpStream::connect_timeout(&addr, STEP_TIMEOUT);
            if listener_probe.is_ok() {
                return Err("shutdown must precede the probe errors".into());
            }
            watchdog?;
            if before_panic.is_ok() {
                return Err("readiness must fail the panic-start probe".into());
            }
            if held.is_ok() {
                return Err("readiness must fail the held-drain probe".into());
            }
            if settled.is_ok() {
                return Err("an unexpected pair must fail the panic assertion".into());
            }
            Ok(())
        },
        STEP_TIMEOUT * 2,
    )?
}
