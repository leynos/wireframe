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
use futures::FutureExt;
use rstest::rstest;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::{Notify, oneshot},
    time::timeout,
};
use wireframe::{
    app::WireframeApp,
    server::{PreambleOutcome, WireframeServer},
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

/// The later outcome registration replaces an earlier legacy callback.
#[rstest]
#[tokio::test]
async fn outcome_registration_replaces_a_legacy_callback(
    factory: impl Fn() -> WireframeApp + Send + Sync + Clone + 'static,
) -> TestResult {
    let legacy_runs = Arc::new(AtomicUsize::new(0));
    let outcome_runs = Arc::new(AtomicUsize::new(0));
    let handover_started = Arc::new(Notify::new());

    let legacy_counter = Arc::clone(&legacy_runs);
    let outcome_counter = Arc::clone(&outcome_runs);
    let started_for_handler = Arc::clone(&handover_started);
    let server = WireframeServer::new(factory)
        .workers(1)
        .with_preamble::<HotlinePreamble>()
        .on_preamble_decode_success(move |_preamble, _stream| {
            let counter = Arc::clone(&legacy_counter);
            Box::pin(async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        })
        .on_preamble_decode_outcome(move |_preamble, _stream| {
            let counter = Arc::clone(&outcome_counter);
            let started = Arc::clone(&started_for_handler);
            async move {
                Ok(PreambleOutcome::handover(
                    move |_handed_over_stream, _handed_over_unread| {
                        let counter_for_future = Arc::clone(&counter);
                        let started_for_future = Arc::clone(&started);
                        Box::pin(async move {
                            counter_for_future.fetch_add(1, Ordering::SeqCst);
                            started_for_future.notify_one();
                            std::future::pending::<()>().await;
                        })
                    },
                ))
            }
            .boxed()
        });

    with_running_server(server, |addr| async move {
        let mut stream = TcpStream::connect(addr).await?;
        stream.write_all(b"TRTPHOTL\x00\x01\x00\x02").await?;
        timeout(STEP_TIMEOUT, handover_started.notified())
            .await
            .map_err(|_| io::Error::other("the outcome hand-over must run"))?;
        assert_eq!(
            legacy_runs.load(Ordering::SeqCst),
            0,
            "the replaced legacy callback must not run"
        );
        assert_eq!(
            outcome_runs.load(Ordering::SeqCst),
            1,
            "only the outcome hand-over may run"
        );
        stream.shutdown().await?;
        Ok(())
    })
    .await?;
    Ok(())
}

/// The later legacy registration replaces an earlier outcome callback.
#[rstest]
#[tokio::test]
async fn legacy_registration_replaces_an_outcome_callback(
    factory: impl Fn() -> WireframeApp + Send + Sync + Clone + 'static,
) -> TestResult {
    let legacy_runs = Arc::new(AtomicUsize::new(0));
    let outcome_runs = Arc::new(AtomicUsize::new(0));
    let legacy_started = Arc::new(Notify::new());

    let legacy_counter = Arc::clone(&legacy_runs);
    let outcome_counter = Arc::clone(&outcome_runs);
    let started_for_legacy = Arc::clone(&legacy_started);
    let server = WireframeServer::new(factory)
        .workers(1)
        .with_preamble::<HotlinePreamble>()
        .on_preamble_decode_outcome(move |_preamble, _stream| {
            let counter = Arc::clone(&outcome_counter);
            async move {
                Ok(PreambleOutcome::handover(
                    move |_handed_over_stream, _handed_over_unread| {
                        let counter_for_future = Arc::clone(&counter);
                        Box::pin(async move {
                            counter_for_future.fetch_add(1, Ordering::SeqCst);
                        })
                    },
                ))
            }
            .boxed()
        })
        .on_preamble_decode_success(move |_preamble, _stream| {
            let counter = Arc::clone(&legacy_counter);
            let started = Arc::clone(&started_for_legacy);
            Box::pin(async move {
                counter.fetch_add(1, Ordering::SeqCst);
                started.notify_one();
                Ok(())
            })
        });

    with_running_server(server, |addr| async move {
        let mut stream = TcpStream::connect(addr).await?;
        stream.write_all(b"TRTPHOTL\x00\x01\x00\x02").await?;
        timeout(STEP_TIMEOUT, legacy_started.notified())
            .await
            .map_err(|_| io::Error::other("the replacement legacy callback must run"))?;
        assert_eq!(
            outcome_runs.load(Ordering::SeqCst),
            0,
            "the replaced outcome callback must not run"
        );
        assert_eq!(
            legacy_runs.load(Ordering::SeqCst),
            1,
            "only the legacy callback may run"
        );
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

/// Bytes arrive once, shutdown cancels the runner, and teardown drains.
#[rstest]
#[tokio::test]
async fn combined_handover_delivers_bytes_and_cancels_with_teardown() -> TestResult {
    let (observed_tx, observed_rx) = oneshot::channel::<Vec<u8>>();
    let observed_slot = Arc::new(Mutex::new(Some(observed_tx)));
    let runner_drops = Arc::new(AtomicUsize::new(0));
    let teardowns = Arc::new(AtomicUsize::new(0));
    let runner_drop_counter = Arc::clone(&runner_drops);
    let teardown_counter = Arc::clone(&teardowns);

    let server = WireframeServer::new(|| -> WireframeApp { WireframeApp::default() })
        .workers(1)
        .with_preamble::<HotlinePreamble>()
        .on_preamble_decode_outcome(move |_preamble, _stream| {
            let observed = Arc::clone(&observed_slot);
            let drop_counter = Arc::clone(&runner_drop_counter);
            let teardown = Arc::clone(&teardown_counter);
            async move {
                Ok(PreambleOutcome::handover_with_teardown(
                    move |mut stream, unread| {
                        let observed = Arc::clone(&observed);
                        let drop_counter = Arc::clone(&drop_counter);
                        Box::pin(async move {
                            let _drop_guard = RunnerDrop(drop_counter);
                            let mut all = unread;
                            if all.len() < RAW_BYTES.len() {
                                let mut rest = vec![0_u8; RAW_BYTES.len() - all.len()];
                                if stream.read_exact(&mut rest).await.is_err() {
                                    return;
                                }
                                all.extend(rest);
                            }
                            if let Ok(mut guard) = observed.lock()
                                && let Some(tx) = guard.take()
                            {
                                let _sent = tx.send(all);
                            }
                            std::future::pending::<()>().await;
                        })
                    },
                    move || {
                        let counter = Arc::clone(&teardown);
                        Box::pin(async move {
                            counter.fetch_add(1, Ordering::SeqCst);
                        })
                    },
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
