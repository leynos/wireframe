//! Terminal-error notification tests for `RoutedResponseStream`.
//!
//! The routed stream must notify the client's `on_error` handler before it
//! yields a terminal error, exactly as the strict `ResponseStream` does. These
//! tests pin the ordering, the exactly-once delivery, and the `is_terminated`
//! semantics while the handler is still pending.

use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use futures::StreamExt;
use tokio::{
    sync::{Notify, mpsc},
    time::timeout,
};

use super::{
    frame_hooks_support::lock_log,
    streaming_infra::{TestStreamEnvelope, spawn_malformed_server, spawn_test_server},
    unsolicited_support::{TEST_CID, push, reply, request, router, terminator},
};
use crate::client::{
    ClientError,
    ClientHookError,
    CorrelationClassifier,
    FrameOrigin,
    UnsolicitedRouter,
    UnsolicitedSinkError,
    WireframeClient,
};

/// Bound on waiting for the error handler to start before failing the test.
const START_TIMEOUT: Duration = Duration::from_secs(5);

/// Build a handler that signals its start, waits for release, then records.
///
/// Signalling the start lets a test distinguish "the transport has no frame
/// yet" from "the terminal error is waiting for its handler".
fn gated_error_handler(
    log: Arc<Mutex<Vec<u8>>>,
    started: Arc<AtomicBool>,
    release: Arc<Notify>,
) -> impl for<'a> Fn(&'a ClientError) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync + 'static
{
    move |_error| {
        let notification_log = Arc::clone(&log);
        let handler_started = Arc::clone(&started);
        let handler_release = Arc::clone(&release);
        Box::pin(async move {
            handler_started.store(true, Ordering::SeqCst);
            handler_release.notified().await;
            lock_log(&notification_log).push(b'N');
        })
    }
}

/// Wait until the gated handler has started, checking the stream stays live.
async fn await_handler_started<S>(stream: &mut S, started: &AtomicBool)
where
    S: futures::Stream + Unpin,
{
    let wait_for_start = async {
        while !started.load(Ordering::SeqCst) {
            assert!(
                futures::poll!(stream.next()).is_pending(),
                "the terminal error must wait for its handler"
            );
            tokio::task::yield_now().await;
        }
    };
    timeout(START_TIMEOUT, wait_for_start)
        .await
        .expect("the error handler must start before the stream terminates");
}

#[tokio::test]
async fn hook_rejection_notifies_before_yielding_once() {
    let frames = vec![reply(TEST_CID, &[1])];
    let server = spawn_test_server(frames, true)
        .await
        .expect("scripted server");
    let log = Arc::new(Mutex::new(Vec::new()));
    let started = Arc::new(AtomicBool::new(false));
    let release = Arc::new(Notify::new());
    let mut client = WireframeClient::builder()
        .on_error(gated_error_handler(
            Arc::clone(&log),
            Arc::clone(&started),
            Arc::clone(&release),
        ))
        .try_after_receive(|_ctx| Err(ClientHookError::new("routed stream frame rejected")))
        .connect(server.addr)
        .await
        .expect("connected client");
    let (mut unsolicited, _sink) = router(8);

    let mut stream = client
        .call_streaming_routed::<TestStreamEnvelope, _>(request(TEST_CID), &mut unsolicited)
        .await
        .expect("routed stream");

    await_handler_started(&mut stream, &started).await;
    assert!(
        !stream.is_terminated(),
        "a stream with a pending terminal error is not terminated"
    );

    release.notify_one();
    let error = stream
        .next()
        .await
        .expect("the stream must yield the terminal error")
        .expect_err("the terminal result must be an error");
    lock_log(&log).push(b'Y');
    assert!(
        matches!(
            error,
            ClientError::HookRejected {
                origin: FrameOrigin::StreamResponse,
                ..
            }
        ),
        "unexpected terminal error: {error:?}"
    );
    assert!(
        error.should_recycle_connection(),
        "a rejected stream frame leaves a pooled connection unsafe"
    );
    assert_eq!(
        &*lock_log(&log),
        b"NY",
        "the error hook must complete before the caller observes the error"
    );
    assert!(
        stream.is_terminated(),
        "termination is visible once the error is delivered"
    );
    assert!(
        stream.next().await.is_none(),
        "the stream is fused after one error"
    );
    assert_eq!(
        &*lock_log(&log),
        b"NY",
        "the handler is notified exactly once"
    );
}

#[tokio::test]
async fn peer_disconnect_notifies_before_yielding_once() {
    let frames = vec![reply(TEST_CID, &[10])];
    let server = spawn_test_server(frames, true)
        .await
        .expect("scripted server");
    let log = Arc::new(Mutex::new(Vec::new()));
    let started = Arc::new(AtomicBool::new(false));
    let release = Arc::new(Notify::new());
    let mut client = WireframeClient::builder()
        .on_error(gated_error_handler(
            Arc::clone(&log),
            Arc::clone(&started),
            Arc::clone(&release),
        ))
        .connect(server.addr)
        .await
        .expect("connected client");
    let (mut unsolicited, _sink) = router(8);

    let mut stream = client
        .call_streaming_routed::<TestStreamEnvelope, _>(request(TEST_CID), &mut unsolicited)
        .await
        .expect("routed stream");

    let first = stream
        .next()
        .await
        .expect("the reply frame")
        .expect("reply");
    assert_eq!(first.payload, vec![10], "the reply precedes the close");

    await_handler_started(&mut stream, &started).await;
    assert!(
        !stream.is_terminated(),
        "a stream with a pending terminal error is not terminated"
    );

    release.notify_one();
    let error = stream
        .next()
        .await
        .expect("the stream must yield the terminal error")
        .expect_err("the terminal result must be an error");
    lock_log(&log).push(b'Y');
    assert!(
        matches!(error, ClientError::Wireframe(crate::WireframeError::Io(_))),
        "unexpected terminal error: {error:?}"
    );
    assert_eq!(
        &*lock_log(&log),
        b"NY",
        "the error hook must complete before the caller observes the error"
    );
    assert!(
        stream.next().await.is_none(),
        "the stream is fused after one error"
    );
    assert_eq!(
        &*lock_log(&log),
        b"NY",
        "the handler is notified exactly once"
    );
}

#[tokio::test]
async fn decode_error_notifies_before_yielding_once() {
    let server = spawn_malformed_server().await.expect("malformed server");
    let log = Arc::new(Mutex::new(Vec::new()));
    let started = Arc::new(AtomicBool::new(false));
    let release = Arc::new(Notify::new());
    let mut client = WireframeClient::builder()
        .on_error(gated_error_handler(
            Arc::clone(&log),
            Arc::clone(&started),
            Arc::clone(&release),
        ))
        .connect(server.addr)
        .await
        .expect("connected client");
    let (mut unsolicited, _sink) = router(8);

    let mut stream = client
        .call_streaming_routed::<TestStreamEnvelope, _>(request(TEST_CID), &mut unsolicited)
        .await
        .expect("routed stream");

    await_handler_started(&mut stream, &started).await;
    assert!(
        !stream.is_terminated(),
        "a stream with a pending terminal error is not terminated"
    );

    release.notify_one();
    let error = stream
        .next()
        .await
        .expect("the stream must yield the terminal error")
        .expect_err("the terminal result must be an error");
    lock_log(&log).push(b'Y');
    assert!(
        matches!(
            error,
            ClientError::Wireframe(crate::WireframeError::Protocol(_))
        ),
        "unexpected terminal error: {error:?}"
    );
    assert_eq!(
        &*lock_log(&log),
        b"NY",
        "the error hook must complete before the caller observes the error"
    );
    assert!(
        stream.next().await.is_none(),
        "the stream is fused after one error"
    );
    assert_eq!(
        &*lock_log(&log),
        b"NY",
        "the handler is notified exactly once"
    );
}

#[tokio::test]
async fn sink_failure_notifies_before_yielding_once() {
    let frames = vec![
        push(None, &[1]),
        reply(TEST_CID, &[10]),
        terminator(Some(TEST_CID)),
    ];
    let server = spawn_test_server(frames, false)
        .await
        .expect("scripted server");
    let log = Arc::new(Mutex::new(Vec::new()));
    let started = Arc::new(AtomicBool::new(false));
    let release = Arc::new(Notify::new());
    let mut client = WireframeClient::builder()
        .on_error(gated_error_handler(
            Arc::clone(&log),
            Arc::clone(&started),
            Arc::clone(&release),
        ))
        .connect(server.addr)
        .await
        .expect("connected client");
    let (sender, receiver) = mpsc::channel(2);
    drop(receiver);
    let mut unsolicited = UnsolicitedRouter::new(CorrelationClassifier, sender);

    let mut stream = client
        .call_streaming_routed::<TestStreamEnvelope, _>(request(TEST_CID), &mut unsolicited)
        .await
        .expect("routed stream");

    await_handler_started(&mut stream, &started).await;
    assert!(
        !stream.is_terminated(),
        "a stream with a pending terminal error is not terminated"
    );

    release.notify_one();
    let error = stream
        .next()
        .await
        .expect("the stream must yield the terminal error")
        .expect_err("the terminal result must be an error");
    lock_log(&log).push(b'Y');
    assert!(
        matches!(
            error,
            ClientError::UnsolicitedSink(UnsolicitedSinkError::Closed)
        ),
        "unexpected terminal error: {error:?}"
    );
    assert!(
        error.should_recycle_connection(),
        "a lost unsolicited frame leaves a pooled connection unsafe"
    );
    assert_eq!(
        &*lock_log(&log),
        b"NY",
        "the error hook must complete before the caller observes the error"
    );
    assert!(
        stream.next().await.is_none(),
        "the stream is fused after one error"
    );
    assert_eq!(
        &*lock_log(&log),
        b"NY",
        "the handler is notified exactly once"
    );
}
