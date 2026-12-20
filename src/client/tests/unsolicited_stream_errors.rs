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
    streaming_infra::{TestServer, TestStreamEnvelope, spawn_malformed_server, spawn_test_server},
    unsolicited_support::{TEST_CID, push, reply, request, router, terminator},
};
use crate::{
    client::{
        ClientCodecConfig,
        ClientError,
        ClientHookError,
        CorrelationClassifier,
        FrameOrigin,
        RoutedResponseStream,
        UnsolicitedRouter,
        UnsolicitedSinkError,
        WireframeClient,
        WireframeClientBuilder,
    },
    rewind_stream::RewindStream,
    serializer::BincodeSerializer,
};

/// Bound on waiting for the error handler to start before failing the test.
const START_TIMEOUT: Duration = Duration::from_secs(5);

/// The routed stream type these tests drive.
type TestRoutedStream<'a> = RoutedResponseStream<
    'a,
    TestStreamEnvelope,
    BincodeSerializer,
    RewindStream<tokio::net::TcpStream>,
    (),
    ClientCodecConfig,
>;

/// Shared state for a handler that waits for the test's release.
struct GatedErrorHandler {
    /// Bytes recorded by the handler, in completion order.
    log: Arc<Mutex<Vec<u8>>>,
    /// Set when the handler first runs.
    started: Arc<AtomicBool>,
    /// Released by the test so the handler can finish.
    release: Arc<Notify>,
}

impl GatedErrorHandler {
    /// Create an unstarted gate.
    fn new() -> Self {
        Self {
            log: Arc::new(Mutex::new(Vec::new())),
            started: Arc::new(AtomicBool::new(false)),
            release: Arc::new(Notify::new()),
        }
    }

    /// Build the client error handler bound to this gate.
    ///
    /// The handler signals its start, waits for release, then records its
    /// completion. Signalling the start lets a test distinguish "the transport
    /// has no frame yet" from "the terminal error is waiting for its handler".
    fn handler(
        &self,
    ) -> impl for<'a> Fn(&'a ClientError) -> Pin<Box<dyn Future<Output = ()> + Send>>
    + Send
    + Sync
    + 'static {
        let log = Arc::clone(&self.log);
        let started = Arc::clone(&self.started);
        let release = Arc::clone(&self.release);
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
}

/// Wait until the gated handler has started, checking the stream stays live.
async fn await_handler_started(stream: &mut TestRoutedStream<'_>, gate: &GatedErrorHandler) {
    let wait_for_start = async {
        while !gate.started.load(Ordering::SeqCst) {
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

/// Finish a gated terminal-error test.
///
/// Releases the handler and asserts the stream stays live while the handler is
/// pending, the handler completes before the error is yielded, delivery is
/// exactly once, and the stream is fused afterwards.
async fn assert_gated_terminal_error(
    stream: &mut TestRoutedStream<'_>,
    gate: &GatedErrorHandler,
    predicate: impl Fn(&ClientError) -> bool,
) {
    await_handler_started(stream, gate).await;
    assert!(
        !stream.is_terminated(),
        "a stream with a pending terminal error is not terminated"
    );

    gate.release.notify_one();
    let error = stream
        .next()
        .await
        .expect("the stream must yield the terminal error")
        .expect_err("the terminal result must be an error");
    lock_log(&gate.log).push(b'Y');
    assert!(predicate(&error), "unexpected terminal error: {error:?}");
    assert!(
        error.should_recycle_connection(),
        "a terminal routed-stream error leaves a pooled connection unsafe"
    );
    assert_eq!(
        &*lock_log(&gate.log),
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
        &*lock_log(&gate.log),
        b"NY",
        "the handler is notified exactly once"
    );
}

/// Expected stream observation before checking the terminal error.
struct TerminalExpectation<P> {
    /// Optional payload expected from the first streamed frame.
    first_payload: Option<Vec<u8>>,
    /// Predicate the terminal error must satisfy.
    predicate: P,
}

/// Run one gated terminal-error scenario against `server`.
///
/// The setup, first-frame check when requested, and gated terminal-error
/// assertions all run inside the server's guarded body, so every failure or
/// panic aborts and awaits the server before returning.
async fn run_gated_scenario<C, P>(
    server: TestServer,
    initial_router: UnsolicitedRouter<TestStreamEnvelope>,
    configure: C,
    expectation: TerminalExpectation<P>,
) where
    C: FnOnce(WireframeClientBuilder) -> WireframeClientBuilder,
    P: Fn(&ClientError) -> bool,
{
    let gate = GatedErrorHandler::new();
    server
        .run(|addr| async move {
            let mut client = configure(WireframeClient::builder().on_error(gate.handler()))
                .connect(addr)
                .await
                .expect("connected client");
            let mut router = initial_router;
            let mut stream = client
                .call_streaming_routed::<TestStreamEnvelope, _>(request(TEST_CID), &mut router)
                .await
                .expect("routed stream");

            if let Some(expected) = expectation.first_payload {
                let first = stream
                    .next()
                    .await
                    .expect("the reply frame")
                    .expect("reply");
                assert_eq!(first.payload, expected, "the reply precedes the close");
            }

            assert_gated_terminal_error(&mut stream, &gate, expectation.predicate).await;
            drop(stream);
            Ok(())
        })
        .await
        .expect("scripted server joins");
}

#[tokio::test]
async fn hook_rejection_notifies_before_yielding_once() {
    let frames = vec![reply(TEST_CID, &[1])];
    let server = spawn_test_server(frames, true)
        .await
        .expect("scripted server");
    let (router, _sink) = router(8);
    run_gated_scenario(
        server,
        router,
        |builder| {
            builder
                .try_after_receive(|_ctx| Err(ClientHookError::new("routed stream frame rejected")))
        },
        TerminalExpectation {
            first_payload: None,
            predicate: |error: &ClientError| {
                matches!(
                    error,
                    ClientError::HookRejected {
                        origin: FrameOrigin::StreamResponse,
                        ..
                    }
                )
            },
        },
    )
    .await;
}

#[tokio::test]
async fn peer_disconnect_notifies_before_yielding_once() {
    let frames = vec![reply(TEST_CID, &[10])];
    let server = spawn_test_server(frames, true)
        .await
        .expect("scripted server");
    let (router, _sink) = router(8);
    run_gated_scenario(
        server,
        router,
        |builder| builder,
        TerminalExpectation {
            first_payload: Some(vec![10]),
            predicate: |error: &ClientError| {
                matches!(error, ClientError::Wireframe(crate::WireframeError::Io(_)))
            },
        },
    )
    .await;
}

#[tokio::test]
async fn decode_error_notifies_before_yielding_once() {
    let server = spawn_malformed_server().await.expect("malformed server");
    let (router, _sink) = router(8);
    run_gated_scenario(
        server,
        router,
        |builder| builder,
        TerminalExpectation {
            first_payload: None,
            predicate: |error: &ClientError| {
                matches!(
                    error,
                    ClientError::Wireframe(crate::WireframeError::Protocol(_))
                )
            },
        },
    )
    .await;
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
    let (sender, receiver) = mpsc::channel(2);
    drop(receiver);
    let router = UnsolicitedRouter::new(CorrelationClassifier, sender);
    run_gated_scenario(
        server,
        router,
        |builder| builder,
        TerminalExpectation {
            first_payload: None,
            predicate: |error: &ClientError| {
                matches!(
                    error,
                    ClientError::UnsolicitedSink(UnsolicitedSinkError::Closed)
                )
            },
        },
    )
    .await;
}
