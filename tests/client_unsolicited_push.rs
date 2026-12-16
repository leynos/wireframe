//! End-to-end coverage for client routing of live server pushes.
//!
//! Each test starts a real [`WireframeServer`], captures the connection's
//! [`PushHandle`] at setup, and pushes a serialized frame through the same
//! path application code uses. The handler is gated until the client's
//! unsolicited sink has observed the push, so the push provably arrives before
//! the reply rather than racing it.
//!
//! [`WireframeServer`]: wireframe::server::WireframeServer
//! [`PushHandle`]: wireframe::push::PushHandle

#![cfg(not(loom))]
#![forbid(unsafe_code)]

#[path = "fixtures/unsolicited_envelope.rs"]
mod envelope;
#[path = "fixtures/client_unsolicited_push.rs"]
mod fixture;

use std::sync::{
    Arc,
    Mutex,
    atomic::{AtomicBool, Ordering},
};

use bytes::Bytes;
use envelope::TestEnvelope;
use fixture::{EVENT_TIMEOUT, spawn_server, stop};
use futures::StreamExt;
use tokio::{
    sync::{Notify, mpsc},
    time::timeout,
};
use wireframe::{
    app::{Envelope, Handler, ResponseHandler, WireframeApp},
    client::{UnsolicitedRouter, WireframeClient},
    codec::{FrameCodec, LengthDelimitedFrameCodec},
    hooks::{ConnectionContext, WireframeProtocol},
    push::PushHandle,
    response::{FrameStream, Response},
};
use wireframe_testing::{TestError, TestResult};

/// Route identifier for the single-reply call.
const CALL_ROUTE: u32 = 1;
/// Route identifier for the streamed reply.
const STREAM_ROUTE: u32 = 2;
/// Message identifier carried by a pushed notification.
const PUSH_ROUTE: u32 = 7;
/// Maximum frame length shared by the server and the push codec.
const MAX_FRAME_LENGTH: usize = 1024;

/// Latch the first handler run until the test has observed the pushed frame.
struct Gate {
    /// Set once the push has reached the client's sink.
    opened: AtomicBool,
    /// Wakes a handler that is already waiting.
    notify: Notify,
}

impl Gate {
    /// Build a closed gate.
    fn new() -> Self {
        Self {
            opened: AtomicBool::new(false),
            notify: Notify::new(),
        }
    }

    /// Open the gate and wake every waiter.
    fn open(&self) {
        self.opened.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    /// Wait until the test opens the gate.
    async fn wait(&self) {
        if self.opened.load(Ordering::SeqCst) {
            return;
        }
        let notified = self.notify.notified();
        if self.opened.load(Ordering::SeqCst) {
            return;
        }
        notified.await;
    }
}

/// Protocol that records the connection's push handle and emits a terminator.
#[derive(Clone, Default)]
struct PushProtocol {
    /// Handle published at connection setup.
    handle: Arc<Mutex<Option<PushHandle<Bytes>>>>,
    /// Wakes [`Self::wait_for_handle`] once the handle is published.
    setup: Arc<Notify>,
}

impl PushProtocol {
    /// Copy the published handle, treating a poisoned lock as absent.
    fn handle(&self) -> Option<PushHandle<Bytes>> {
        self.handle.lock().ok().and_then(|guard| guard.clone())
    }

    /// Wait, bounded by [`EVENT_TIMEOUT`], for the setup hook to publish a
    /// handle.
    async fn wait_for_handle(&self) -> TestResult<PushHandle<Bytes>> {
        if let Some(handle) = self.handle() {
            return Ok(handle);
        }
        let notified = self.setup.notified();
        if let Some(handle) = self.handle() {
            return Ok(handle);
        }
        timeout(EVENT_TIMEOUT, notified)
            .await
            .map_err(|_| TestError::Msg("connection setup did not publish a push handle".into()))?;
        self.handle()
            .ok_or_else(|| TestError::Msg("push handle missing after setup".into()))
    }
}

impl WireframeProtocol for PushProtocol {
    type Frame = Bytes;
    type ProtocolError = ();

    fn on_connection_setup(&self, handle: PushHandle<Self::Frame>, _ctx: &mut ConnectionContext) {
        if let Ok(mut slot) = self.handle.lock() {
            *slot = Some(handle);
        }
        self.setup.notify_waiters();
    }

    fn stream_end_frame(&self, _ctx: &mut ConnectionContext) -> Option<Self::Frame> {
        terminator_frame().ok()
    }
}

/// Build the application shared by both scenarios.
///
/// The streaming route yields its first frame, then waits for `gate` before
/// yielding the second. `first_frame` is notified between them so the test can
/// push a notification between two reply frames.
fn build_app(
    protocol: PushProtocol,
    gate: Arc<Gate>,
    first_frame: Arc<Notify>,
) -> wireframe::Result<WireframeApp> {
    let call_gate = Arc::clone(&gate);
    let call_handler: Handler<Envelope> = Arc::new(move |_request: &Envelope, _| {
        let handler_gate = Arc::clone(&call_gate);
        Box::pin(async move {
            handler_gate.wait().await;
        })
    });

    let stream_handler: ResponseHandler<Envelope> = Arc::new(move |_request: &Envelope, _| {
        let stream_gate = Arc::clone(&gate);
        let handler_first_frame = Arc::clone(&first_frame);
        Box::pin(async move {
            let stream: FrameStream<Envelope, ()> = Box::pin(async_stream::try_stream! {
                yield Envelope::new(STREAM_ROUTE, None, vec![10]);
                handler_first_frame.notify_one();
                stream_gate.wait().await;
                yield Envelope::new(STREAM_ROUTE, None, vec![20]);
            });
            Response::Stream(stream)
        })
    });

    Ok(WireframeApp::default()
        .route(CALL_ROUTE, call_handler)?
        .route_response(STREAM_ROUTE, stream_handler)?
        .with_protocol(protocol))
}

/// Serialize `envelope` and wrap it once as a codec frame for a push.
fn push_frame(envelope: &TestEnvelope) -> TestResult<Bytes> {
    let payload = envelope.to_bytes()?;
    Ok(LengthDelimitedFrameCodec::new(MAX_FRAME_LENGTH).wrap_payload(payload))
}

/// Build the protocol terminator as a codec frame.
fn terminator_frame() -> TestResult<Bytes> {
    let terminator = TestEnvelope {
        id: 0,
        correlation_id: None,
        payload: Vec::new(),
    };
    push_frame(&terminator)
}

/// Build a client request for `route`.
fn request(route: u32, payload: &[u8]) -> TestEnvelope {
    TestEnvelope {
        id: route,
        correlation_id: None,
        payload: payload.to_vec(),
    }
}

/// Build the pushed notification.
fn notification(payload: &[u8]) -> TestEnvelope {
    TestEnvelope {
        id: PUSH_ROUTE,
        correlation_id: None,
        payload: payload.to_vec(),
    }
}

/// Push one frame and wait until the client's sink observes it.
///
/// The handler gate stays closed until this returns, which proves the push was
/// read, classified, and delivered before the reply was produced.
async fn push_and_observe(
    protocol: &PushProtocol,
    sink: &mut mpsc::Receiver<TestEnvelope>,
    frame: &TestEnvelope,
    gate: &Gate,
) -> TestResult<TestEnvelope> {
    let handle = protocol.wait_for_handle().await?;
    handle.push_low_priority(push_frame(frame)?).await?;
    let observed = timeout(EVENT_TIMEOUT, sink.recv())
        .await
        .map_err(|_| TestError::Msg("the client did not route the push".into()))?
        .ok_or_else(|| TestError::Msg("the unsolicited sink closed before delivery".into()))?;
    gate.open();
    Ok(observed)
}

#[tokio::test]
async fn call_returns_the_reply_after_routing_a_live_push() {
    let protocol = PushProtocol::default();
    let gate = Arc::new(Gate::new());
    let app = build_app(protocol.clone(), Arc::clone(&gate), Arc::new(Notify::new())).expect("app");
    let (addr, shutdown) = spawn_server(app).await.expect("server");
    let mut client = WireframeClient::builder()
        .connect(addr)
        .await
        .expect("connect");
    let (mut router, mut sink) = UnsolicitedRouter::<TestEnvelope>::channel(capacity(8));

    let request_frame = request(CALL_ROUTE, b"ping");
    let call = client.call_correlated_routed(request_frame, &mut router);
    let pushed_frame = notification(b"news");
    let pushed = push_and_observe(&protocol, &mut sink, &pushed_frame, &gate);
    let (reply_result, push_result) = timeout(EVENT_TIMEOUT, async { tokio::join!(call, pushed) })
        .await
        .expect("the routed call timed out");

    let reply = reply_result.expect("the reply");
    let observed = push_result.expect("the routed push");
    assert_eq!(reply.payload, b"ping", "the reply is returned");
    assert_eq!(
        observed.payload,
        b"news".to_vec(),
        "the push reached the application sink before the reply"
    );

    // The same connection completes a later exchange once the gate is open.
    let second = client
        .call_correlated_routed(request(CALL_ROUTE, b"pong"), &mut router)
        .await
        .expect("second routed call");
    assert_eq!(
        second.payload,
        b"pong".to_vec(),
        "a routed call leaves the connection usable"
    );

    client.close().await;
    stop(&shutdown).await.expect("server stop");
}

#[tokio::test]
async fn stream_completes_after_routing_a_live_push() {
    let protocol = PushProtocol::default();
    let gate = Arc::new(Gate::new());
    let first_frame = Arc::new(Notify::new());
    let app = build_app(
        protocol.clone(),
        Arc::clone(&gate),
        Arc::clone(&first_frame),
    )
    .expect("app");
    let (addr, shutdown) = spawn_server(app).await.expect("server");
    let mut client = WireframeClient::builder()
        .connect(addr)
        .await
        .expect("connect");
    let (mut router, mut sink) = UnsolicitedRouter::<TestEnvelope>::channel(capacity(8));

    let mut stream = client
        .call_streaming_routed::<TestEnvelope, _>(request(STREAM_ROUTE, b""), &mut router)
        .await
        .expect("routed stream");
    let collect = async {
        let mut frames = Vec::new();
        while let Some(frame) = stream.next().await {
            frames.push(frame?);
        }
        Ok::<_, wireframe::client::ClientError>(frames)
    };
    let pushed_frame = notification(b"news");
    let pushed = async {
        // Wait until the first reply frame has been yielded, so the push lands
        // between the two stream frames rather than before the stream starts.
        first_frame.notified().await;
        push_and_observe(&protocol, &mut sink, &pushed_frame, &gate).await
    };
    let (frames_result, push_result) =
        timeout(EVENT_TIMEOUT, async { tokio::join!(collect, pushed) })
            .await
            .expect("the routed stream timed out");

    let frames = frames_result.expect("the reply frames");
    let observed = push_result.expect("the routed push");
    let payloads: Vec<Vec<u8>> = frames.iter().map(|frame| frame.payload.clone()).collect();
    assert_eq!(
        payloads,
        vec![vec![10], vec![20]],
        "the push does not end the stream"
    );
    assert_eq!(
        observed.payload,
        b"news".to_vec(),
        "the push reached the application sink"
    );

    // The stream consumed its terminator, so the next exchange starts clean.
    let second = client
        .call_correlated_routed(request(CALL_ROUTE, b"pong"), &mut router)
        .await
        .expect("second routed call");
    assert_eq!(
        second.payload,
        b"pong".to_vec(),
        "a routed stream leaves the connection usable"
    );

    client.close().await;
    stop(&shutdown).await.expect("server stop");
}

/// Build a non-zero sink capacity.
fn capacity(value: usize) -> std::num::NonZeroUsize {
    std::num::NonZeroUsize::new(value).expect("test capacity must be non-zero")
}
