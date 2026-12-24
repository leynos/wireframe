//! Real-socket characterization of the server codec-driver emission boundary.
//!
//! Each test builds every expected frame from the documented wire layouts and
//! never encodes with the codec under test. The default layout is a four-byte
//! big-endian payload length followed by the payload; the fixed-header layout
//! is the 20-byte header documented on `FixedHeaderFrameCodec`. This suite
//! pins the packet path (fragment, serialize, wrap, hook, write) and the
//! already-native paths (push, stream terminator) over a raw TCP peer.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

#[path = "common/boundary_harness.rs"]
mod boundary_harness;
#[path = "codec_driver_boundary_tcp/cases.rs"]
mod cases;
#[path = "common/hook_recorder.rs"]
mod hook_recorder;

use std::{
    net::SocketAddr,
    num::NonZeroUsize,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use boundary_harness::{
    EVENT_TIMEOUT,
    FIXED_HEADER_LEN,
    ReadFrame,
    encode_default_frame,
    encode_fixed_header_frame,
    read_default_frame_or_eof,
    read_fixed_frame_or_eof,
    read_n_or_eof,
    serialize_envelope,
    spawn_server,
    stop,
};
use bytes::Bytes;
use futures::stream;
use hook_recorder::{Event, HookLog, MARKER, RecordingProtocol};
use tokio::{
    io::{AsyncRead, AsyncWriteExt},
    net::TcpStream,
    time::{Instant, sleep, timeout},
};
use wireframe::{
    app::{Envelope, Handler, ResponseHandler, WireframeApp},
    codec::{LengthDelimitedFrameCodec, MIN_FRAME_LENGTH, examples::FixedHeaderFrameCodec},
    fragment::{FragmentHeader, FragmentationConfig, decode_fragment_payload},
    hooks::{ConnectionContext, WireframeProtocol},
    push::PushHandle,
    response::{FrameStream, Response},
    serializer::{BincodeSerializer, Serializer},
    server::ServerShutdown,
};
use wireframe_testing::TestResult;

/// Route every scenario requests.
const ROUTE: u32 = 11;
/// Correlation identifier sent with every request.
const CORRELATION: u64 = 7;
/// Frame budget that splits the chosen reply into three fragments.
const FRAGMENT_BUDGET: usize = 96;
/// Logical message cap for the fragmented server.
const MESSAGE_CAP: usize = 4096;

/// Codec layout under test; both are registered examples or the default.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CodecKind {
    /// The default four-byte length-delimited codec.
    Default,
    /// The fixed-header example codec.
    FixedHeader,
}

impl CodecKind {
    /// Encode a serialized request in this codec's layout.
    fn request_frame(self, serialized: &[u8]) -> TestResult<Vec<u8>> {
        match self {
            Self::Default => encode_default_frame(serialized),
            Self::FixedHeader => encode_fixed_header_frame(serialized, 0),
        }
    }

    /// Encode a serialized reply in this codec's layout.
    fn response_wire(self, serialized: &[u8]) -> TestResult<Vec<u8>> {
        match self {
            Self::Default => encode_default_frame(serialized),
            Self::FixedHeader => encode_fixed_header_frame(serialized, 0),
        }
    }

    /// Read one frame in this codec's layout, or `None` at clean end-of-file.
    async fn read<R: AsyncRead + Unpin>(self, stream: &mut R) -> TestResult<Option<ReadFrame>> {
        match self {
            Self::Default => read_default_frame_or_eof(stream).await,
            Self::FixedHeader => read_fixed_frame_or_eof(stream).await,
        }
    }
}

/// Which frame-length limit the reply is measured against.
#[derive(Clone, Copy, Debug)]
enum Limit {
    /// The default codec limit, comfortably above the reply.
    Default,
    /// A limit below the serialized reply length.
    Below,
    /// A limit exactly at the serialized reply length.
    At,
    /// A limit one byte below the serialized reply length.
    Over,
}

/// Build a handler that replies with `payload`.
fn reply_handler(payload: Vec<u8>) -> ResponseHandler<Envelope> {
    Arc::new(move |_request: &Envelope, _| {
        let reply = payload.clone();
        Box::pin(async move { Response::Single(Envelope::new(ROUTE, None, reply)) })
    })
}

/// Echo handler: the unit route forwards the request payload as the reply.
fn echo_handler() -> Handler<Envelope> { Arc::new(|_request: &Envelope, _| Box::pin(async {})) }

/// Handler that streams one frame, so the connection emits a terminator.
fn stream_handler(frame: Envelope) -> ResponseHandler<Envelope> {
    Arc::new(move |_request: &Envelope, _| {
        let reply = frame.clone();
        Box::pin(async move {
            let frames: FrameStream<Envelope, ()> = Box::pin(stream::iter(vec![Ok(reply)]));
            Response::Stream(frames)
        })
    })
}

/// Protocol whose hook grows every frame past the codec limit.
struct GrowingProtocol {
    /// Bytes added to each frame by the hook.
    extra: usize,
}

impl WireframeProtocol for GrowingProtocol {
    type Frame = Bytes;
    type ProtocolError = ();

    fn before_send(&self, frame: &mut Self::Frame, _ctx: &mut ConnectionContext) {
        let mut bytes = frame.to_vec();
        bytes.resize(bytes.len().saturating_add(self.extra), 0xff);
        *frame = Bytes::from(bytes);
    }
}

/// Spawn a one-worker server whose codec kind and payload length are chosen.
async fn spawn_kind(
    kind: CodecKind,
    max: usize,
    payload: Vec<u8>,
) -> TestResult<(SocketAddr, ServerShutdown)> {
    let handler = reply_handler(payload);
    match kind {
        CodecKind::Default => {
            let app = WireframeApp::<BincodeSerializer, (), Envelope>::new()?
                .with_codec(LengthDelimitedFrameCodec::new(max))
                .route_response(ROUTE, handler)?;
            spawn_server(app).await
        }
        CodecKind::FixedHeader => {
            let app = WireframeApp::<BincodeSerializer, (), Envelope>::new()?
                .with_codec(FixedHeaderFrameCodec::new(max))
                .route_response(ROUTE, handler)?;
            spawn_server(app).await
        }
    }
}

/// Write one serialized request frame in the codec's layout.
async fn write_request(
    client: &mut TcpStream,
    kind: CodecKind,
    correlation: u64,
    payload: &[u8],
) -> TestResult<()> {
    let serialized = serialize_envelope(ROUTE, Some(correlation), payload)?;
    let frame = kind.request_frame(&serialized)?;
    timeout(EVENT_TIMEOUT, client.write_all(&frame)).await??;
    Ok(())
}

/// Wait until connection setup has published a push handle.
async fn wait_for_push_handle(log: &HookLog) -> TestResult<PushHandle<Bytes>> {
    let deadline = Instant::now() + EVENT_TIMEOUT;
    loop {
        if let Some(handle) = log.push_handle() {
            return Ok(handle);
        }
        if Instant::now() >= deadline {
            return Err("connection setup did not publish a push handle".into());
        }
        sleep(Duration::from_millis(5)).await;
    }
}

/// Wait for the connection's completion hook to be recorded.
async fn wait_for_command_end(log: &HookLog) -> TestResult<()> {
    let deadline = Instant::now() + EVENT_TIMEOUT;
    loop {
        if log
            .events()
            .iter()
            .any(|event| matches!(event, Event::CommandEnd))
        {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("on_command_end did not run before the timeout".into());
        }
        sleep(Duration::from_millis(5)).await;
    }
}

/// Build a fragmentation configuration and its payload cap.
fn fragmentation() -> TestResult<(FragmentationConfig, usize)> {
    let message_cap = NonZeroUsize::new(MESSAGE_CAP).ok_or("message cap must be non-zero")?;
    let config = FragmentationConfig::for_frame_budget(
        FRAGMENT_BUDGET,
        message_cap,
        Duration::from_secs(30),
    )
    .ok_or("frame budget must accommodate fragmentation")?;
    Ok((config, config.fragment_payload_cap.get()))
}

/// Append the recording protocol's marker to one frame.
fn marked(mut frame: Vec<u8>) -> Vec<u8> {
    frame.push(MARKER);
    frame
}
