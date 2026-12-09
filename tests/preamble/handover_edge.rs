//! Edge cases for the success-callback slot and buffered hand-over prefixes.

use std::{
    io,
    sync::{
        Arc,
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use bincode::de::read::Reader;
use futures::{FutureExt, future::BoxFuture};
use rstest::rstest;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::{Notify, oneshot},
    time::timeout,
};
use wireframe::{
    app::WireframeApp,
    server::{
        PreambleOutcome,
        PreambleSuccessHandler,
        RawPhaseHandler,
        RawPhaseTeardown,
        ServerShutdown,
        WireframeServer,
    },
};
use wireframe_testing::{TestResult, factory, unused_listener, wait_for_server_readiness};

use super::{HotlinePreamble, RAW_BYTES, STEP_TIMEOUT, with_running_server};

/// A preamble whose decoder peeks at the next byte without consuming it.
///
/// A message coalesced with the marker therefore ends up in the leftover that
/// `read_preamble` returns, which is the buffered-prefix path a hand-over must
/// preserve.
#[derive(Debug)]
struct PeekingPreamble {
    /// The consumed marker byte.
    _marker: u8,
}

impl<'de> bincode::BorrowDecode<'de, ()> for PeekingPreamble {
    fn borrow_decode<D: bincode::de::BorrowDecoder<'de, Context = ()>>(
        decoder: &mut D,
    ) -> Result<Self, bincode::error::DecodeError> {
        let marker: u8 = bincode::Decode::decode(decoder)?;
        if decoder.reader().peek_read(1).is_none() {
            return Err(bincode::error::DecodeError::UnexpectedEnd { additional: 1 });
        }
        Ok(Self { _marker: marker })
    }
}

/// Which success callback is registered last.
#[derive(Clone, Copy, Debug)]
enum RegistrationOrder {
    /// Legacy first, then outcome.
    LegacyThenOutcome,
    /// Outcome first, then legacy.
    OutcomeThenLegacy,
}

/// Legacy callback that records a run and reports the winner.
fn counting_legacy(
    counter: Arc<AtomicUsize>,
    started: Arc<Notify>,
) -> impl PreambleSuccessHandler<HotlinePreamble> {
    move |_preamble, _stream| {
        let counter_for_future = Arc::clone(&counter);
        let started_for_future = Arc::clone(&started);
        async move {
            counter_for_future.fetch_add(1, Ordering::SeqCst);
            started_for_future.notify_one();
            Ok(())
        }
        .boxed()
    }
}

/// Runner used by [`counting_outcome`].
fn counting_outcome_runner(counter: Arc<AtomicUsize>, started: Arc<Notify>) -> RawPhaseHandler {
    Box::new(move |_handed_over_stream, _handed_over_unread| {
        let counter_for_future = Arc::clone(&counter);
        let started_for_future = Arc::clone(&started);
        Box::pin(async move {
            counter_for_future.fetch_add(1, Ordering::SeqCst);
            started_for_future.notify_one();
            std::future::pending::<()>().await;
        })
    })
}

/// Outcome callback that hands over to a runner recording its run.
fn counting_outcome(
    counter: Arc<AtomicUsize>,
    started: Arc<Notify>,
) -> impl for<'a> Fn(
    &'a HotlinePreamble,
    &'a mut TcpStream,
) -> BoxFuture<'a, io::Result<PreambleOutcome>>
+ Send
+ Sync
+ 'static {
    move |_preamble, _stream| {
        let counter_for_handoff = Arc::clone(&counter);
        let started_for_handoff = Arc::clone(&started);
        async move {
            Ok(PreambleOutcome::handover(counting_outcome_runner(
                counter_for_handoff,
                started_for_handoff,
            )))
        }
        .boxed()
    }
}

/// Counters and signal shared by the registration-order cases.
struct OrderProbe {
    /// Legacy callback run count.
    legacy_runs: Arc<AtomicUsize>,
    /// Outcome runner run count.
    outcome_runs: Arc<AtomicUsize>,
    /// Signals which callback ran.
    started: Arc<Notify>,
}

/// Build a server with both success callbacks in the requested order.
fn server_with_order<F>(
    factory: F,
    order: RegistrationOrder,
    probe: &OrderProbe,
) -> WireframeServer<F, HotlinePreamble>
where
    F: Fn() -> WireframeApp + Send + Sync + Clone + 'static,
{
    let server = WireframeServer::new(factory)
        .workers(1)
        .with_preamble::<HotlinePreamble>();
    let legacy = counting_legacy(Arc::clone(&probe.legacy_runs), Arc::clone(&probe.started));
    let outcome = counting_outcome(Arc::clone(&probe.outcome_runs), Arc::clone(&probe.started));
    match order {
        RegistrationOrder::LegacyThenOutcome => server
            .on_preamble_decode_success(legacy)
            .on_preamble_decode_outcome(outcome),
        RegistrationOrder::OutcomeThenLegacy => server
            .on_preamble_decode_outcome(outcome)
            .on_preamble_decode_success(legacy),
    }
}

/// The later success registration replaces the earlier callback.
#[rstest]
#[case::outcome_last(RegistrationOrder::LegacyThenOutcome)]
#[case::legacy_last(RegistrationOrder::OutcomeThenLegacy)]
#[tokio::test]
async fn later_registration_replaces_the_earlier_success_callback(
    factory: impl Fn() -> WireframeApp + Send + Sync + Clone + 'static,
    #[case] order: RegistrationOrder,
) -> TestResult {
    let probe = OrderProbe {
        legacy_runs: Arc::new(AtomicUsize::new(0)),
        outcome_runs: Arc::new(AtomicUsize::new(0)),
        started: Arc::new(Notify::new()),
    };
    let server = server_with_order(factory, order, &probe);

    with_running_server(server, |addr| async move {
        let mut stream = TcpStream::connect(addr).await?;
        stream.write_all(b"TRTPHOTL\x00\x01\x00\x02").await?;
        timeout(STEP_TIMEOUT, probe.started.notified())
            .await
            .map_err(|_| io::Error::other("the winning success callback must run"))?;
        match order {
            RegistrationOrder::LegacyThenOutcome => {
                assert_eq!(
                    probe.legacy_runs.load(Ordering::SeqCst),
                    0,
                    "the replaced legacy callback must not run"
                );
                assert_eq!(
                    probe.outcome_runs.load(Ordering::SeqCst),
                    1,
                    "only the outcome hand-over may run"
                );
            }
            RegistrationOrder::OutcomeThenLegacy => {
                assert_eq!(
                    probe.outcome_runs.load(Ordering::SeqCst),
                    0,
                    "the replaced outcome callback must not run"
                );
                assert_eq!(
                    probe.legacy_runs.load(Ordering::SeqCst),
                    1,
                    "only the legacy callback may run"
                );
            }
        }
        stream.shutdown().await?;
        Ok(())
    })
    .await?;
    Ok(())
}

/// A non-empty buffered prefix precedes the socket bytes at hand-over.
#[rstest]
#[tokio::test]
async fn raw_handover_preserves_a_buffered_prefix() -> TestResult {
    let (observed_tx, observed_rx) = oneshot::channel::<(Vec<u8>, Vec<u8>)>();
    let observed_slot = Arc::new(Mutex::new(Some(observed_tx)));
    let server = WireframeServer::new(|| -> WireframeApp { WireframeApp::default() })
        .workers(1)
        .with_preamble::<PeekingPreamble>()
        .on_preamble_decode_outcome(move |_preamble: &PeekingPreamble, _stream| {
            let slot = Arc::clone(&observed_slot);
            async move {
                Ok(PreambleOutcome::handover(move |mut stream, unread| {
                    let slot_for_future = Arc::clone(&slot);
                    Box::pin(async move {
                        let buffered = unread.clone();
                        let mut all = unread;
                        if all.len() < RAW_BYTES.len() {
                            let mut rest = vec![0_u8; RAW_BYTES.len() - all.len()];
                            if stream.read_exact(&mut rest).await.is_err() {
                                return;
                            }
                            all.extend(rest);
                        }
                        if let Ok(mut guard) = slot_for_future.lock()
                            && let Some(tx) = guard.take()
                        {
                            let _sent = tx.send((buffered, all));
                        }
                    })
                }))
            }
            .boxed()
        });

    with_running_server(server, |addr| async move {
        let mut stream = TcpStream::connect(addr).await?;
        let mut bytes = vec![0x7f_u8];
        bytes.extend_from_slice(RAW_BYTES);
        stream.write_all(&bytes).await?;
        let (buffered, all) = timeout(STEP_TIMEOUT, observed_rx).await??;
        assert_eq!(
            buffered,
            RAW_BYTES.get(..1).unwrap_or_default(),
            "the decoder must leave exactly the peeked byte buffered"
        );
        assert_eq!(
            all, RAW_BYTES,
            "the buffered prefix must precede the socket bytes exactly once"
        );
        Ok(())
    })
    .await?;
    Ok(())
}

/// Signals when the raw runner future is dropped.
struct RunnerDrop(Arc<AtomicUsize>);

impl Drop for RunnerDrop {
    fn drop(&mut self) { self.0.fetch_add(1, Ordering::SeqCst); }
}

/// Combine the handed-over bytes with the rest still in the socket.
async fn collect_raw(stream: &mut TcpStream, unread: Vec<u8>) -> Option<Vec<u8>> {
    let mut all = unread;
    if all.len() < RAW_BYTES.len() {
        let mut rest = vec![0_u8; RAW_BYTES.len() - all.len()];
        if stream.read_exact(&mut rest).await.is_err() {
            return None;
        }
        all.extend(rest);
    }
    Some(all)
}

/// Runner used by the combined scenario.
fn combined_runner(
    observed: Arc<Mutex<Option<oneshot::Sender<Vec<u8>>>>>,
    runner_drops: Arc<AtomicUsize>,
) -> RawPhaseHandler {
    Box::new(move |mut stream, unread| {
        let observed_for_future = Arc::clone(&observed);
        let drop_counter_for_future = Arc::clone(&runner_drops);
        Box::pin(async move {
            let _drop_guard = RunnerDrop(drop_counter_for_future);
            let Some(all) = collect_raw(&mut stream, unread).await else {
                return;
            };
            if let Ok(mut guard) = observed_for_future.lock()
                && let Some(tx) = guard.take()
            {
                let _sent = tx.send(all);
            }
            std::future::pending::<()>().await;
        })
    })
}

/// Teardown used by the combined scenario.
fn combined_teardown(teardowns: Arc<AtomicUsize>) -> RawPhaseTeardown {
    Box::new(move || {
        let counter = Arc::clone(&teardowns);
        Box::pin(async move {
            counter.fetch_add(1, Ordering::SeqCst);
        })
    })
}

/// Spawn a server whose hand-over reports bytes, runner drops, and teardown.
async fn spawn_combined_server(
    observed_slot: Arc<Mutex<Option<oneshot::Sender<Vec<u8>>>>>,
    runner_drops: Arc<AtomicUsize>,
    teardowns: Arc<AtomicUsize>,
) -> TestResult<(std::net::SocketAddr, ServerShutdown)> {
    let server = WireframeServer::new(|| -> WireframeApp { WireframeApp::default() })
        .workers(1)
        .with_preamble::<HotlinePreamble>()
        .on_preamble_decode_outcome(move |_preamble, _stream| {
            let observed = Arc::clone(&observed_slot);
            let drop_counter = Arc::clone(&runner_drops);
            let teardown = Arc::clone(&teardowns);
            async move {
                Ok(PreambleOutcome::handover_with_teardown(
                    combined_runner(observed, drop_counter),
                    combined_teardown(teardown),
                ))
            }
            .boxed()
        });

    let listener = unused_listener()?;
    let bound = server.bind_existing_listener(listener)?;
    let addr = bound
        .local_addr()
        .ok_or_else(|| io::Error::other("server local address missing"))?;
    let (ready_tx, ready_rx) = oneshot::channel();
    let shutdown = bound.ready_signal(ready_tx).spawn().await?;
    wait_for_server_readiness(ready_rx).await?;
    Ok((addr, shutdown))
}

/// Bytes arrive once, shutdown cancels the runner, and teardown drains.
#[rstest]
#[tokio::test]
async fn combined_handover_delivers_bytes_and_cancels_with_teardown() -> TestResult {
    let (observed_tx, observed_rx) = oneshot::channel::<Vec<u8>>();
    let observed_slot = Arc::new(Mutex::new(Some(observed_tx)));
    let runner_drops = Arc::new(AtomicUsize::new(0));
    let teardowns = Arc::new(AtomicUsize::new(0));
    let (addr, shutdown) = spawn_combined_server(
        Arc::clone(&observed_slot),
        Arc::clone(&runner_drops),
        Arc::clone(&teardowns),
    )
    .await?;

    let mut stream = TcpStream::connect(addr).await?;
    let mut bytes = b"TRTPHOTL\x00\x01\x00\x02".to_vec();
    bytes.extend_from_slice(RAW_BYTES);
    stream.write_all(&bytes).await?;

    let observed = timeout(STEP_TIMEOUT, observed_rx).await??;
    assert_eq!(
        observed, RAW_BYTES,
        "the raw phase must receive the post-preamble bytes exactly once"
    );

    shutdown.stop();
    timeout(STEP_TIMEOUT, shutdown.drained())
        .await
        .map_err(|_| io::Error::other("server shutdown did not cancel the raw phase"))??;
    assert_eq!(
        runner_drops.load(Ordering::SeqCst),
        1,
        "shutdown must drop the pending runner exactly once"
    );
    assert_eq!(
        teardowns.load(Ordering::SeqCst),
        1,
        "the separate teardown must run exactly once after cancellation"
    );
    Ok(())
}
