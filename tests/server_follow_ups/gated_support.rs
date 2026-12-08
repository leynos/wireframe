//! Shared transport gate and push-handle capture for the follow-up wire tests.
//!
//! The gate holds every write after a byte threshold so a test can queue a
//! concurrent push while the connection is mid-reply. The capture hands that
//! test the push handle connection setup received.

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
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::oneshot,
};
use wireframe::{
    app::Envelope,
    hooks::{ConnectionContext, WireframeProtocol},
    push::PushHandle,
    serializer::{BincodeSerializer, Serializer},
};
use wireframe_testing::{TestError, TestResult, encode_frame};

use crate::{REPLY_PAYLOAD, REQUEST_CORRELATION, harness::ROUTE};

/// Protocol that records the push handle handed to connection setup.
#[derive(Clone, Default)]
pub(super) struct HandleCapture {
    /// Handle captured by the most recent setup.
    handle: Arc<Mutex<Option<PushHandle<Bytes>>>>,
}

impl HandleCapture {
    /// Clone the captured handle, failing before setup has run.
    pub(super) fn handle(&self) -> TestResult<PushHandle<Bytes>> {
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

    fn stream_end_frame(&self, _ctx: &mut ConnectionContext) -> Option<Self::Frame> {
        Some(Bytes::from_static(b"END"))
    }
}

/// Gate that holds the writer after the reply prefix and releases on command.
#[derive(Default)]
pub(super) struct ReleaseGate {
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
    pub(super) fn new() -> (Arc<Self>, oneshot::Receiver<()>) {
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
    pub(super) fn release(&self) {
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
pub(super) struct GatedWriter<W> {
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
    pub(super) fn new(inner: W, gate_threshold: usize, gate: Arc<ReleaseGate>) -> Self {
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

/// Exact wire length of the stamped immediate reply frame.
pub(super) fn expected_reply_frame_len() -> TestResult<usize> {
    let reply = Envelope::new(ROUTE, Some(REQUEST_CORRELATION), vec![REPLY_PAYLOAD]);
    expected_frame_len(&reply)
}

/// Exact wire length of one frame, given the envelope the protocol emits.
fn expected_frame_len(frame: &Envelope) -> TestResult<usize> {
    let payload = BincodeSerializer
        .serialize(frame)
        .map_err(|error| TestError::Msg(format!("serialize a frame: {error}")))?;
    let mut codec = tokio_util::codec::LengthDelimitedCodec::builder().new_codec();
    Ok(encode_frame(&mut codec, payload)?.len())
}
