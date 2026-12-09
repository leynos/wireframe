//! Outcome-driven raw hand-over tests.
//!
//! These tests drive a real `WireframeServer`: the preamble outcome hands the
//! accepted stream to application code that never enters the framed
//! application, and the exact bytes following the preamble must reach that
//! owner once.

use std::{
    io,
    sync::{
        Arc,
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use futures::FutureExt;
use rstest::rstest;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::{Notify, oneshot},
    time::timeout,
};
use wireframe::{
    app::{Envelope, Packet, WireframeApp},
    client::WireframeClient,
    server::{PreambleOutcome, WireframeServer},
};
use wireframe_testing::{TestResult, factory, unused_listener, wait_for_server_readiness};

use crate::support::{HotlinePreamble, with_running_server};

/// Upper bound for every handshake and shutdown step.
const STEP_TIMEOUT: Duration = Duration::from_secs(5);

/// Bytes the peer sends after the preamble in the same write.
const RAW_BYTES: &[u8] = b"HTXF-RAW";

/// Send the Hotline preamble followed by raw bytes in one write.
async fn send_preamble_with_raw(stream: &mut TcpStream) -> io::Result<()> {
    let mut bytes = b"TRTPHOTL\x00\x01\x00\x02".to_vec();
    bytes.extend_from_slice(RAW_BYTES);
    stream.write_all(&bytes).await
}

/// Build an outcome handler that hands the connection to `handler`.
fn handover_server<F, H>(factory: F, handler: H) -> WireframeServer<F, HotlinePreamble>
where
    F: Fn() -> WireframeApp + Send + Sync + Clone + 'static,
    H: FnOnce(TcpStream, Vec<u8>) -> futures::future::BoxFuture<'static, ()> + Send + 'static,
{
    let handler_slot = Arc::new(Mutex::new(Some(handler)));
    WireframeServer::new(factory)
        .workers(1)
        .with_preamble::<HotlinePreamble>()
        .on_preamble_decode_outcome(move |_preamble, _stream| {
            let handler_for_call = Arc::clone(&handler_slot);
            async move {
                let handover = handler_for_call
                    .lock()
                    .map_err(|_| io::Error::other("handover slot poisoned"))?
                    .take()
                    .ok_or_else(|| io::Error::other("handover handler ran twice"))?;
                Ok(PreambleOutcome::handover(handover))
            }
            .boxed()
        })
}

/// The hand-over owner receives every byte after the preamble exactly once.
#[rstest]
#[tokio::test]
async fn raw_handover_receives_the_bytes_after_the_preamble(
    factory: impl Fn() -> WireframeApp + Send + Sync + Clone + 'static,
) -> TestResult {
    let (observed_tx, observed_rx) = oneshot::channel::<Vec<u8>>();
    let observed_slot = Arc::new(Mutex::new(Some(observed_tx)));
    let server = handover_server(factory, move |mut stream, unread| {
        let observed_for_handler = Arc::clone(&observed_slot);
        Box::pin(async move {
            // Consume the handed-over bytes first; only the remainder can
            // still be waiting in the socket.
            let mut all = unread;
            assert!(
                RAW_BYTES.starts_with(&all),
                "the handed-over bytes must be the exact prefix of the raw phase"
            );
            if all.len() < RAW_BYTES.len() {
                let mut rest = vec![0_u8; RAW_BYTES.len() - all.len()];
                if stream.read_exact(&mut rest).await.is_err() {
                    return;
                }
                all.extend(rest);
            }
            if let Ok(mut slot) = observed_for_handler.lock()
                && let Some(tx) = slot.take()
            {
                let _sent = tx.send(all);
            }
        })
    });

    with_running_server(server, |addr| async move {
        let mut stream = TcpStream::connect(addr).await?;
        send_preamble_with_raw(&mut stream).await?;
        let observed = timeout(STEP_TIMEOUT, observed_rx).await??;
        assert_eq!(
            observed, RAW_BYTES,
            "the raw phase must receive the post-preamble bytes exactly once"
        );
        Ok(())
    })
    .await?;
    Ok(())
}

/// Framed outcomes still reach the configured application.
#[rstest]
#[tokio::test]
async fn framed_outcome_continues_into_the_application() -> TestResult {
    let (dispatched_tx, dispatched_rx) = oneshot::channel::<()>();
    let dispatched_slot = Arc::new(Mutex::new(Some(dispatched_tx)));
    let slot_for_factory = Arc::clone(&dispatched_slot);
    let factory = move || -> wireframe::Result<WireframeApp> {
        let slot_for_handler = Arc::clone(&slot_for_factory);
        WireframeApp::default().route(
            1,
            Arc::new(move |_request: &Envelope| {
                let slot = Arc::clone(&slot_for_handler);
                Box::pin(async move {
                    if let Ok(mut guard) = slot.lock()
                        && let Some(tx) = guard.take()
                    {
                        let _sent = tx.send(());
                    }
                })
            }),
        )
    };

    let server = WireframeServer::new(factory)
        .workers(1)
        .with_preamble::<HotlinePreamble>()
        .on_preamble_decode_outcome(|_preamble, _stream| {
            async { Ok(PreambleOutcome::Framed) }.boxed()
        });

    with_running_server(server, |addr| async move {
        let request = Envelope::new(1, Some(7), b"framed".to_vec());
        let mut client = WireframeClient::builder()
            .with_preamble(HotlinePreamble {
                magic: HotlinePreamble::MAGIC,
                min_version: 1,
                client_version: 2,
            })
            .connect(addr)
            .await?;
        let reply = timeout(STEP_TIMEOUT, client.call_correlated(request))
            .await
            .map_err(|_| io::Error::other("the framed request must receive a reply"))??;
        client.close().await;

        assert_eq!(reply.id(), 1, "the reply must carry the routed identifier");
        assert_eq!(
            reply.payload_bytes(),
            b"framed",
            "the application must echo the request payload"
        );
        timeout(STEP_TIMEOUT, dispatched_rx)
            .await
            .map_err(|_| io::Error::other("the framed connection never reached a route"))??;
        Ok(())
    })
    .await?;
    Ok(())
}

/// A server stop cancels a raw phase that never finishes on its own.
#[rstest]
#[tokio::test]
async fn server_stop_cancels_a_pending_raw_phase(
    factory: impl Fn() -> WireframeApp + Send + Sync + Clone + 'static,
) -> TestResult {
    let (started_tx, started_rx) = oneshot::channel::<()>();
    let started_slot = Arc::new(Mutex::new(Some(started_tx)));
    let server = handover_server(factory, move |stream, _unread| {
        let started_for_handler = Arc::clone(&started_slot);
        Box::pin(async move {
            // The pending future must own the connection until shutdown
            // cancels it; otherwise the peer sees a close too early.
            let _stream = stream;
            if let Ok(mut slot) = started_for_handler.lock()
                && let Some(tx) = slot.take()
            {
                let _sent = tx.send(());
            }
            std::future::pending::<()>().await;
        })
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
    // Send only the preamble. Bytes left unread in the socket would make the
    // eventual close a reset instead of a FIN, which is a different scenario
    // from the one under test.
    stream.write_all(b"TRTPHOTL\x00\x01\x00\x02").await?;
    timeout(STEP_TIMEOUT, started_rx).await??;

    // While the raw phase is pending it owns the connection: the peer must
    // see neither data nor a close.
    let mut probe = [0_u8; 1];
    assert!(
        timeout(Duration::from_millis(100), stream.read(&mut probe))
            .await
            .is_err(),
        "the pending raw phase must keep the connection open"
    );

    shutdown.stop();
    timeout(STEP_TIMEOUT, shutdown.drained())
        .await
        .map_err(|_| io::Error::other("server shutdown did not cancel the raw phase"))??;

    let closed = timeout(STEP_TIMEOUT, stream.read(&mut probe)).await??;
    assert_eq!(
        closed, 0,
        "cancelling the raw phase must close the connection"
    );
    Ok(())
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
