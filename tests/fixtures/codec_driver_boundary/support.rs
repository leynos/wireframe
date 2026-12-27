//! Protocols, serializer and stream doubles for the boundary BDD world.
//!
//! The recording hook protocol never mutates a frame, so the wire assertions
//! compare exact bytes. The pushing protocol queues one frame during setup, and
//! the rejecting serializer accepts inbound requests while refusing every
//! outbound encode.

use std::{
    error::Error,
    io,
    num::NonZeroUsize,
    pin::Pin,
    sync::{
        Arc,
        Mutex,
        PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use bytes::Bytes;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use wireframe::{
    app::{Envelope, ResponseHandler},
    fragment::FragmentationConfig,
    frame::FrameMetadata,
    hooks::{ConnectionContext, WireframeProtocol},
    message::{DecodeWith, DeserializeContext, EncodeWith},
    push::{PushHandle, PushPolicy, PushPriority},
    response::Response,
    serializer::{BincodeSerializer, MessageCompatibilitySerializer, Serializer},
};
use wireframe_testing::TestResult;

/// Route every scenario targets.
pub(super) const ROUTE: u32 = 11;
/// Correlation identifier sent with every request.
pub(super) const CORRELATION: u64 = 7;
/// Frame budget that splits the chosen reply into three fragments.
pub(super) const FRAGMENT_BUDGET: usize = 96;
/// Logical message cap for fragmented scenarios.
pub(super) const MESSAGE_CAP: usize = 4096;
/// Reply payload for the unfragmented scenarios.
pub(super) const REPLY_PAYLOAD: &[u8] = b"reply";
/// Pushed frame payload for the push scenario.
pub(super) const PUSH_PAYLOAD: &[u8] = b"push-frame";
/// Client request payload for the streaming scenario.
pub(super) const CLIENT_REQUEST: &[u8] = b"client-request";
/// Streaming header prefixed to every emitted chunk.
pub(super) const STREAM_HEADER: &[u8] = b"HD";
/// Two-chunk streaming body.
pub(super) const STREAM_BODY: &[u8] = b"abcdefgh";
/// Chunk size that splits [`STREAM_BODY`] into two frames.
pub(super) const STREAM_CHUNK: usize = 4;

/// Lock a mutex, recovering the guard if an earlier holder panicked.
pub(super) fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Derive the fragmentation configuration and its payload cap.
pub(super) fn fragmentation() -> TestResult<(FragmentationConfig, usize)> {
    let message_cap = NonZeroUsize::new(MESSAGE_CAP).ok_or("message cap must be non-zero")?;
    let config = FragmentationConfig::for_frame_budget(
        FRAGMENT_BUDGET,
        message_cap,
        Duration::from_secs(30),
    )
    .ok_or("frame budget must accommodate fragmentation")?;
    Ok((config, config.fragment_payload_cap.get()))
}

/// Handler that replies with one fixed envelope.
pub(super) fn reply_handler(payload: Vec<u8>) -> ResponseHandler<Envelope> {
    Arc::new(move |_request: &Envelope, _| {
        let reply = payload.clone();
        Box::pin(async move { Response::Single(Envelope::new(ROUTE, None, reply)) })
    })
}

/// Frame types whose payload can be observed without mutation.
pub(super) trait ObservedPayload: Clone + Send + Sync + 'static {
    /// Return the payload bytes of this frame.
    fn observed_payload(&self) -> Vec<u8>;
}

impl ObservedPayload for Bytes {
    fn observed_payload(&self) -> Vec<u8> { self.to_vec() }
}

/// Protocol that records each `before_send` payload and leaves the frame alone.
pub(super) struct RecordingHookProtocol<F> {
    /// Frames the hook observed.
    observed: Arc<Mutex<Vec<Vec<u8>>>>,
    /// Ties the protocol to its frame type.
    _frame: std::marker::PhantomData<fn(F)>,
}

impl<F: ObservedPayload> RecordingHookProtocol<F> {
    /// Build a protocol that records hooks into `observed`.
    pub(super) const fn new(observed: Arc<Mutex<Vec<Vec<u8>>>>) -> Self {
        Self {
            observed,
            _frame: std::marker::PhantomData,
        }
    }
}

impl<F: ObservedPayload> WireframeProtocol for RecordingHookProtocol<F> {
    type Frame = F;
    type ProtocolError = ();

    fn before_send(&self, frame: &mut Self::Frame, _ctx: &mut ConnectionContext) {
        lock(&self.observed).push(frame.observed_payload());
    }
}

/// Protocol that pushes one frame during connection setup.
pub(super) struct PushOnSetupProtocol {
    /// Frame queued during connection setup.
    frame: Bytes,
}

impl PushOnSetupProtocol {
    /// Build a protocol that pushes `frame` during setup.
    pub(super) const fn new(frame: Bytes) -> Self { Self { frame } }
}

impl WireframeProtocol for PushOnSetupProtocol {
    type Frame = Bytes;
    type ProtocolError = ();

    fn on_connection_setup(&self, handle: PushHandle<Self::Frame>, _ctx: &mut ConnectionContext) {
        let _pushed = handle.try_push(
            self.frame.clone(),
            PushPriority::High,
            PushPolicy::DropIfFull,
        );
    }
}

/// Serializer whose inbound path works and whose outbound path always fails.
#[derive(Default)]
pub(super) struct RejectingSerializer;

impl MessageCompatibilitySerializer for RejectingSerializer {}

impl Serializer for RejectingSerializer {
    fn serialize<M>(&self, _value: &M) -> Result<Vec<u8>, Box<dyn Error + Send + Sync>>
    where
        M: EncodeWith<Self>,
    {
        Err("scripted serializer rejection".into())
    }

    fn deserialize<M>(&self, bytes: &[u8]) -> Result<(M, usize), Box<dyn Error + Send + Sync>>
    where
        M: DecodeWith<Self>,
    {
        M::decode_with(self, bytes, &DeserializeContext::empty())
    }

    fn deserialize_with_context<M>(
        &self,
        bytes: &[u8],
        context: &DeserializeContext<'_>,
    ) -> Result<(M, usize), Box<dyn Error + Send + Sync>>
    where
        M: DecodeWith<Self>,
    {
        M::decode_with(self, bytes, context)
    }

    fn should_deserialize_after_parse(&self) -> bool { false }
}

impl FrameMetadata for RejectingSerializer {
    type Frame = Envelope;
    type Error = bincode::error::DecodeError;

    fn parse(&self, src: &[u8]) -> Result<(Self::Frame, usize), Self::Error> {
        BincodeSerializer.parse(src)
    }
}

/// Stream that replays `input` and fails its second write attempt.
pub(super) struct ScriptedStream {
    /// Bytes the peer sent before the write failure.
    input: Vec<u8>,
    /// Offset of the next byte to replay.
    read_pos: usize,
    /// Number of write attempts so far.
    attempts: Arc<AtomicUsize>,
    /// Bytes accepted by earlier write attempts.
    captured: Arc<Mutex<Vec<u8>>>,
}

impl ScriptedStream {
    /// Build a stream that replays `input` and fails its second write attempt.
    pub(super) fn new(input: Vec<u8>) -> Self {
        Self {
            input,
            read_pos: 0,
            attempts: Arc::new(AtomicUsize::new(0)),
            captured: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Share the buffer of bytes accepted by earlier write attempts.
    pub(super) fn captured_handle(&self) -> Arc<Mutex<Vec<u8>>> { Arc::clone(&self.captured) }

    /// Share the write-attempt count.
    pub(super) fn attempts_handle(&self) -> Arc<AtomicUsize> { Arc::clone(&self.attempts) }
}

impl AsyncRead for ScriptedStream {
    fn poll_read(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let remaining = this.input.get(this.read_pos..).unwrap_or_default();
        let take = remaining.len().min(buf.remaining());
        if let Some(chunk) = remaining.get(..take) {
            buf.put_slice(chunk);
        }
        this.read_pos += take;
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for ScriptedStream {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let attempt = this.attempts.fetch_add(1, Ordering::SeqCst);
        if attempt == 1 {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "scripted write failure",
            )));
        }
        lock(&this.captured).extend_from_slice(buf);
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}
