//! A concurrent push interleaves with a reply only at a frame boundary.
//!
//! The transport accepts the reply prefix, signals the test, and holds every
//! later write until released. While it is held, another task queues a push
//! through the handle captured at connection setup. The released connection
//! must deliver the reply, then its follow-ups, then the push, with every
//! frame intact and every correlation identifier preserved.

use std::{
    io,
    pin::Pin,
    sync::{
        Arc,
        Mutex,
        PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll, Waker},
};

use bytes::Bytes;
use futures::StreamExt;
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf, duplex},
    sync::oneshot,
    time::timeout,
};
use tokio_util::codec::Framed;
use wireframe::{
    app::{Envelope, ResponseHandler, WireframeApp},
    codec::FrameCodec,
    correlation::CorrelatableFrame,
    hooks::{ConnectionContext, WireframeProtocol},
    push::PushHandle,
    serializer::{BincodeSerializer, Serializer},
};
use wireframe_testing::{TestError, TestResult, encode_frame};

use crate::{
    CONCURRENT_PUSH,
    FIRST_FOLLOW_UP,
    GATED_BUFFER,
    OTHER_CORRELATION,
    REPLY_PAYLOAD,
    REQUEST_CORRELATION,
    SECOND_FOLLOW_UP,
    composed_response,
    harness::{
        ROUTE,
        STEP_TIMEOUT,
        build_request,
        client_codec,
        decode_unmarked_envelope,
        next_frame,
    },
};

/// Protocol that records the push handle handed to connection setup.
#[derive(Clone, Default)]
struct HandleCapture {
    /// Handle captured by the most recent setup.
    handle: Arc<Mutex<Option<PushHandle<Bytes>>>>,
}

impl HandleCapture {
    /// Clone the captured handle, failing before setup has run.
    fn handle(&self) -> TestResult<PushHandle<Bytes>> {
        self.handle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or_else(|| TestError::Msg("connection setup must capture the push handle".into()))
    }
}

impl WireframeProtocol for HandleCapture {
    type Frame = Bytes;
    type ProtocolError = ();

    fn on_connection_setup(&self, handle: PushHandle<Self::Frame>, _ctx: &mut ConnectionContext) {
        *self.handle.lock().unwrap_or_else(PoisonError::into_inner) = Some(handle);
    }
}

/// Gate that holds the writer after the reply prefix and releases on command.
#[derive(Default)]
struct ReleaseGate {
    /// Whether the test has released the writer.
    released: AtomicBool,
    /// Whether the reply prefix has been signalled.
    signalled: AtomicBool,
    /// Waker registered by a write waiting for release.
    waker: Mutex<Option<Waker>>,
    /// Signal the reply prefix reached the transport.
    reached: Mutex<Option<oneshot::Sender<()>>>,
}

impl ReleaseGate {
    /// Build the gate and the receiver its prefix signal will fire.
    fn new() -> (Arc<Self>, oneshot::Receiver<()>) {
        let (sender, receiver) = oneshot::channel();
        let gate = Self {
            reached: Mutex::new(Some(sender)),
            ..Self::default()
        };
        (Arc::new(gate), receiver)
    }

    /// Signal once that the reply prefix has been written.
    fn signal_reached(&self) {
        if self.signalled.swap(true, Ordering::SeqCst) {
            return;
        }
        take_and_run(&self.reached, |sender| {
            let _sent = sender.send(());
        });
    }

    /// Let every waiting write proceed.
    fn release(&self) {
        self.released.store(true, Ordering::SeqCst);
        take_and_run(&self.waker, Waker::wake);
    }

    /// Resolve once the test has released the writer.
    fn poll_released(&self, cx: &mut Context<'_>) -> Poll<()> {
        if self.released.load(Ordering::SeqCst) {
            return Poll::Ready(());
        }
        *self.waker.lock().unwrap_or_else(PoisonError::into_inner) = Some(cx.waker().clone());
        // The release may have run between the first check and storing the
        // waker; checking again closes that window because `release` takes the
        // waker it finds.
        if self.released.load(Ordering::SeqCst) {
            return Poll::Ready(());
        }
        Poll::Pending
    }
}

/// Take the continuation stored in `slot`, if any, and run it.
fn take_and_run<T>(slot: &Mutex<Option<T>>, run: impl FnOnce(T)) {
    let taken = slot.lock().unwrap_or_else(PoisonError::into_inner).take();
    if let Some(value) = taken {
        run(value);
    }
}

/// Transport that accepts the reply prefix and then waits for release.
struct GatedWriter<W> {
    /// Wrapped transport half.
    inner: W,
    /// Bytes the transport has accepted so far.
    written: usize,
    /// Bytes accepted before the gate arms, inside the reply frame.
    gate_threshold: usize,
    /// Gate controlling the writes that follow the threshold.
    gate: Arc<ReleaseGate>,
}

impl<W> GatedWriter<W> {
    /// Wrap `inner`, arming the gate after `gate_threshold` bytes.
    fn new(inner: W, gate_threshold: usize, gate: Arc<ReleaseGate>) -> Self {
        Self {
            inner,
            written: 0,
            gate_threshold,
            gate,
        }
    }
}

impl<W: AsyncRead + Unpin> AsyncRead for GatedWriter<W> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_read(cx, buf)
    }
}

impl<W: AsyncWrite + Unpin> AsyncWrite for GatedWriter<W> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if this.written >= this.gate_threshold && this.gate.poll_released(cx).is_pending() {
            return Poll::Pending;
        }
        // Stop at the threshold even when the caller offers more, so the gate
        // always arms inside a partially written reply.
        let remaining = this.gate_threshold.saturating_sub(this.written);
        let accepted = if remaining == 0 {
            buf
        } else {
            buf.get(..buf.len().min(remaining)).unwrap_or(buf)
        };
        let polled = Pin::new(&mut this.inner).poll_write(cx, accepted);
        if let Poll::Ready(Ok(written)) = &polled {
            this.written = this.written.saturating_add(*written);
            if this.written >= this.gate_threshold {
                this.gate.signal_reached();
            }
        }
        polled
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// Exact wire length of the stamped reply frame.
fn expected_reply_frame_len() -> TestResult<usize> {
    let reply = Envelope::new(ROUTE, Some(REQUEST_CORRELATION), vec![REPLY_PAYLOAD]);
    let payload = BincodeSerializer
        .serialize(&reply)
        .map_err(|error| TestError::Msg(format!("serialize the reply: {error}")))?;
    let mut codec = tokio_util::codec::LengthDelimitedCodec::builder().new_codec();
    Ok(encode_frame(&mut codec, payload)?.len())
}

/// A push from another task reaches the wire only at a frame boundary.
#[tokio::test]
async fn a_concurrent_push_interleaves_only_at_a_frame_boundary() -> TestResult {
    let capture = HandleCapture::default();
    let handler: ResponseHandler<Envelope> =
        Arc::new(|_request: &Envelope| Box::pin(async { composed_response() }));
    let app: WireframeApp = WireframeApp::default()
        .route_response(ROUTE, handler)
        .map_err(|error| TestError::Msg(format!("register the route: {error}")))?
        .with_protocol(capture.clone());
    let prepared_app = app
        .prepare()
        .await
        .map_err(|error| -> Box<dyn std::error::Error + Send + Sync> { Box::new(error) })?;
    let prepared_template = Arc::new(prepared_app);

    let (gate, reached) = ReleaseGate::new();
    let (mut client, server) = duplex(GATED_BUFFER);
    let gate_threshold = expected_reply_frame_len()?.div_euclid(2).max(1);
    let writer = GatedWriter::new(server, gate_threshold, Arc::clone(&gate));
    let connection = tokio::spawn({
        let owned_prepared = Arc::clone(&prepared_template);
        async move { owned_prepared.handle_connection_result(writer).await }
    });

    client.write_all(&build_request(ROUTE)?).await?;
    timeout(STEP_TIMEOUT, reached)
        .await
        .map_err(|_| TestError::Msg("the reply prefix never reached the transport".into()))?
        .map_err(|_| TestError::Msg("the prefix signal was dropped".into()))?;

    let handle = capture.handle()?;
    tokio::spawn(async move {
        handle
            .push_high_priority(Bytes::from_static(CONCURRENT_PUSH))
            .await
    })
    .await
    .map_err(|_| TestError::Msg("the push task panicked".into()))?
    .map_err(|error| TestError::Msg(format!("the push was rejected: {error:?}")))?;
    gate.release();

    let mut frames = Framed::new(client, client_codec().decoder());
    let reply = next_frame(&mut frames).await?;
    let first_follow_up = next_frame(&mut frames).await?;
    let second_follow_up = next_frame(&mut frames).await?;
    frames.get_mut().shutdown().await?;
    let push = next_frame(&mut frames).await?;
    let end = timeout(STEP_TIMEOUT, frames.next())
        .await
        .map_err(|_| TestError::Msg("the connection did not close".into()))?
        .transpose()
        .map_err(TestError::from)?;

    timeout(STEP_TIMEOUT, connection)
        .await
        .map_err(|_| TestError::Msg("the connection task did not finish".into()))?
        .map_err(|_| TestError::Msg("the connection task panicked".into()))??;

    assert_gated_frames(
        &[&reply, &first_follow_up, &second_follow_up, &push],
        end.is_none(),
    )
}

/// Require intact frames, the declared order, and exactly one push.
fn assert_gated_frames(frames: &[&Bytes], closed: bool) -> TestResult {
    let reply = frames
        .first()
        .copied()
        .ok_or_else(|| TestError::Msg("the reply frame is missing".into()))?;
    let first_follow_up = frames
        .get(1)
        .copied()
        .ok_or_else(|| TestError::Msg("the first follow-up is missing".into()))?;
    let second_follow_up = frames
        .get(2)
        .copied()
        .ok_or_else(|| TestError::Msg("the second follow-up is missing".into()))?;
    let push = frames
        .get(3)
        .copied()
        .ok_or_else(|| TestError::Msg("the concurrent push is missing".into()))?;
    let decoded_reply = decode_unmarked_envelope(reply)?;
    let decoded_first = decode_unmarked_envelope(first_follow_up)?;
    let decoded_second = decode_unmarked_envelope(second_follow_up)?;
    let checks = [
        (
            "the reply must carry the request correlation",
            decoded_reply.correlation_id() == Some(REQUEST_CORRELATION),
        ),
        (
            "the reply must keep its payload",
            decoded_reply.payload_bytes() == [REPLY_PAYLOAD],
        ),
        (
            "the first follow-up must keep its own correlation",
            decoded_first.correlation_id() == Some(OTHER_CORRELATION),
        ),
        (
            "the first follow-up must keep its payload",
            decoded_first.payload_bytes() == [FIRST_FOLLOW_UP],
        ),
        (
            "the second follow-up must keep its absent correlation",
            decoded_second.correlation_id().is_none(),
        ),
        (
            "the second follow-up must keep its payload",
            decoded_second.payload_bytes() == [SECOND_FOLLOW_UP],
        ),
        (
            "the concurrent push must arrive intact once",
            push.as_ref() == CONCURRENT_PUSH,
        ),
    ];
    if let Some((message, _)) = checks.iter().find(|(_, passed)| !*passed) {
        return Err(TestError::Msg((*message).into()));
    }
    if !closed {
        return Err(TestError::Msg(
            "the connection must close after the push".into(),
        ));
    }
    Ok(())
}
