//! Error-path tests for the supplied-transport hand-over.
//!
//! The tests exercise the flush-failure path of
//! `WireframeClient::into_transport` in `src/client/transport.rs`. They check
//! that the error hook and teardown run once and that a failed flush releases
//! the transport before teardown, so a teardown waiting for the peer to
//! observe closure cannot block the error return.

use std::sync::{
    Arc,
    Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use rstest::rstest;
use tokio::{
    io::{AsyncReadExt, duplex},
    sync::oneshot,
    time::timeout,
};
use wireframe::client::{ClientError, WireframeClient};
use wireframe_testing::TestResult;

use super::{FailingFlushStream, STEP_TIMEOUT};

/// Fire a oneshot sender held in a mutex, if it is still present.
fn send_signal(slot: &Mutex<Option<oneshot::Sender<()>>>) {
    if let Ok(mut guard) = slot.lock()
        && let Some(tx) = guard.take()
    {
        let _sent = tx.send(());
    }
}

/// Await a oneshot receiver held in a mutex, releasing the lock first.
async fn await_signal(slot: &Mutex<Option<oneshot::Receiver<()>>>) {
    let receiver = slot.lock().ok().and_then(|mut guard| guard.take());
    if let Some(rx) = receiver {
        let _released = rx.await;
    }
}

/// A flush failure runs the error hook and teardown, and withholds the stream.
#[rstest]
#[tokio::test]
async fn into_transport_flush_failure_runs_hooks_once() -> TestResult {
    let (client_stream, _peer) = duplex(4096);
    let fail_flush = Arc::new(AtomicBool::new(false));
    let teardown_runs = Arc::new(AtomicUsize::new(0));
    let error_hook_runs = Arc::new(AtomicUsize::new(0));
    let teardown_counter = Arc::clone(&teardown_runs);
    let error_counter = Arc::clone(&error_hook_runs);
    let stream = FailingFlushStream {
        inner: client_stream,
        fail_flush: Arc::clone(&fail_flush),
    };

    let builder = WireframeClient::builder()
        .for_stream::<FailingFlushStream>()
        .on_connection_setup(|| async {})
        .on_connection_teardown(move |()| {
            let counter = Arc::clone(&teardown_counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
            }
        })
        .on_error(move |_error: &ClientError| {
            let counter = Arc::clone(&error_counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
            }
        });
    let client = timeout(STEP_TIMEOUT, builder.connect_with(stream)).await??;

    fail_flush.store(true, Ordering::SeqCst);
    let result = timeout(STEP_TIMEOUT, client.into_transport()).await?;
    assert!(
        result.is_err(),
        "a flush failure must not hand over the stream"
    );
    assert_eq!(
        teardown_runs.load(Ordering::SeqCst),
        1,
        "a failed hand-over must run teardown exactly once"
    );
    assert_eq!(
        error_hook_runs.load(Ordering::SeqCst),
        1,
        "a failed hand-over must run the error hook exactly once"
    );
    Ok(())
}

/// A flush failure closes the transport before teardown can observe it.
#[rstest]
#[tokio::test]
async fn into_transport_flush_failure_releases_the_transport_before_teardown() -> TestResult {
    let (client_stream, mut peer) = duplex(4096);
    let fail_flush = Arc::new(AtomicBool::new(false));
    let (teardown_started_tx, teardown_started_rx) = oneshot::channel::<()>();
    let (peer_closed_tx, peer_closed_rx) = oneshot::channel::<()>();
    let started_slot = Arc::new(Mutex::new(Some(teardown_started_tx)));
    let closed_slot = Arc::new(Mutex::new(Some(peer_closed_rx)));
    let stream = FailingFlushStream {
        inner: client_stream,
        fail_flush: Arc::clone(&fail_flush),
    };

    let builder = WireframeClient::builder()
        .for_stream::<FailingFlushStream>()
        .on_connection_setup(|| async {})
        .on_connection_teardown(move |()| {
            let started = Arc::clone(&started_slot);
            let closed = Arc::clone(&closed_slot);
            async move {
                send_signal(&started);
                await_signal(&closed).await;
            }
        });
    let client = timeout(STEP_TIMEOUT, builder.connect_with(stream)).await??;
    fail_flush.store(true, Ordering::SeqCst);

    let (result, ()) = timeout(STEP_TIMEOUT, async move {
        let handover = client.into_transport();
        let observe = async move {
            teardown_started_rx.await.expect("teardown must start");
            let mut probe = [0_u8; 1];
            let read = peer.read(&mut probe).await.expect("read the peer");
            assert_eq!(read, 0, "the transport must close before teardown waits");
            let _sent = peer_closed_tx.send(());
        };
        tokio::join!(handover, observe)
    })
    .await?;

    assert!(
        result.is_err(),
        "a flush failure must not hand over the stream"
    );
    Ok(())
}
