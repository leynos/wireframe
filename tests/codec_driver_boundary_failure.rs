//! In-memory failure coverage for the codec driver's send boundary.
//!
//! A scripted stream models a peer that accepts the first frame and then
//! loses the connection, and a refusing serializer models a reply that cannot
//! be encoded. Both pin the documented failure contract: nothing after the
//! first fragment is written, the typed failure is reported, and connection
//! teardown runs exactly once.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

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

use googletest::prelude::*;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use wireframe::{
    app::{Envelope, ResponseHandler, WireframeApp},
    codec::FrameCodec,
    fragment::{
        FragmentHeader,
        FragmentIndex,
        FragmentationConfig,
        MessageId,
        encode_fragment_payload,
    },
    frame::FrameMetadata,
    message::{DecodeWith, DeserializeContext, EncodeWith},
    response::Response,
    serializer::{BincodeSerializer, MessageCompatibilitySerializer, Serializer},
};
use wireframe_testing::TestResult;

/// Route every scenario requests.
const ROUTE: u32 = 11;
/// Correlation identifier sent with every request.
const CORRELATION: u64 = 7;
/// Frame budget that splits the reply into three fragments.
const FRAGMENT_BUDGET: usize = 96;
/// Logical message cap for the fragmented reply.
const MESSAGE_CAP: usize = 4096;

/// Build a handler that replies with `payload`.
fn reply_handler(payload: Vec<u8>) -> ResponseHandler<Envelope> {
    Arc::new(move |_request: &Envelope, _| {
        let reply = payload.clone();
        Box::pin(async move { Response::Single(Envelope::new(ROUTE, None, reply)) })
    })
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

/// Prefix `serialized` with the default four-byte network-order length.
#[expect(
    clippy::big_endian_bytes,
    reason = "the default frame length prefix is defined in network byte order"
)]
fn length_delimited_wire(serialized: &[u8]) -> TestResult<Vec<u8>> {
    let len = u32::try_from(serialized.len()).map_err(|_| "frame length exceeds u32")?;
    let mut wire = len.to_be_bytes().to_vec();
    wire.extend_from_slice(serialized);
    Ok(wire)
}

/// Encode the empty request in the default four-byte length layout.
fn request_wire() -> TestResult<Vec<u8>> {
    let serialized =
        BincodeSerializer.serialize(&Envelope::new(ROUTE, Some(CORRELATION), Vec::new()))?;
    length_delimited_wire(&serialized)
}

/// Stream that replays `input`, then fails writes at one chosen attempt.
struct ScriptedStream {
    /// Bytes the peer sent before the write failure.
    input: Vec<u8>,
    /// Offset of the next byte to replay.
    read_pos: usize,
    /// Number of write attempts so far.
    attempts: Arc<AtomicUsize>,
    /// Zero-based write attempt that fails.
    fail_on_write: usize,
    /// Bytes accepted by earlier write attempts.
    captured: Arc<Mutex<Vec<u8>>>,
}

impl ScriptedStream {
    /// Build a stream that replays `input` and fails attempt `fail_on_write`.
    fn new(input: Vec<u8>, fail_on_write: usize) -> Self {
        Self {
            input,
            read_pos: 0,
            attempts: Arc::new(AtomicUsize::new(0)),
            fail_on_write,
            captured: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Share the buffer of bytes accepted by earlier write attempts.
    fn captured_handle(&self) -> Arc<Mutex<Vec<u8>>> { Arc::clone(&self.captured) }

    /// Share the write-attempt count.
    fn attempts_handle(&self) -> Arc<AtomicUsize> { Arc::clone(&self.attempts) }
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
        if attempt == this.fail_on_write {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "scripted write failure",
            )));
        }
        this.captured
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(buf);
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// Serializer whose inbound path works and whose outbound path always fails.
#[derive(Default)]
struct RejectingSerializer;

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

/// Install setup and teardown hooks that count connection teardown calls.
fn teardown_app<S, C>(
    app: WireframeApp<S, (), Envelope, C>,
    calls: Arc<AtomicUsize>,
) -> TestResult<WireframeApp<S, (), Envelope, C>>
where
    S: Serializer + Send + Sync,
    C: FrameCodec,
{
    Ok(app
        .on_connection_setup(|_| async {})?
        .on_connection_teardown(move |()| {
            let teardown_calls = Arc::clone(&calls);
            async move {
                teardown_calls.fetch_add(1, Ordering::SeqCst);
            }
        })?)
}

/// Clone the bytes accepted by earlier writes.
fn captured_snapshot(buffer: &Arc<Mutex<Vec<u8>>>) -> Vec<u8> {
    buffer
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

#[tokio::test]
async fn write_failure_stops_fragment_batch_and_tears_down_once() -> TestResult<()> {
    let (config, cap) = fragmentation()?;
    let payload = vec![0x33; cap.saturating_mul(2).saturating_add(1)];
    let teardown_calls = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&teardown_calls);
    let app = WireframeApp::<BincodeSerializer, (), Envelope>::new()?
        .route_response(ROUTE, reply_handler(payload.clone()))?
        .fragmentation(Some(config));
    let prepared_app = teardown_app(app, calls)?;
    let prepared = prepared_app
        .prepare()
        .await
        .map_err(|error| format!("prepare failed: {error}"))?;
    let stream = ScriptedStream::new(request_wire()?, 1);
    let captured_handle = stream.captured_handle();
    let attempts_handle = stream.attempts_handle();

    let error = prepared
        .handle_connection_result(stream)
        .await
        .expect_err("a failed fragment write must be reported");
    assert_that!(
        error.to_string(),
        contains_substring("scripted write failure")
    );

    let header = FragmentHeader::new(MessageId::new(0), FragmentIndex::zero(), false);
    let first_chunk = payload
        .get(..cap)
        .ok_or("the payload must cover one fragment")?;
    let encoded = encode_fragment_payload(header, first_chunk)?;
    let serialized =
        BincodeSerializer.serialize(&Envelope::new(ROUTE, Some(CORRELATION), encoded))?;
    let expected = length_delimited_wire(&serialized)?;
    assert_that!(
        &captured_snapshot(&captured_handle),
        eq(&expected),
        "the peer receives exactly the first fragment frame"
    );
    assert_that!(
        attempts_handle.load(Ordering::SeqCst),
        eq(2usize),
        "the failed second write stops the batch before another fragment is attempted"
    );
    assert_that!(
        teardown_calls.load(Ordering::SeqCst),
        eq(1usize),
        "teardown must run exactly once after a failed fragment write"
    );
    Ok(())
}

#[tokio::test]
async fn rejecting_serializer_writes_nothing_and_tears_down_once() -> TestResult<()> {
    let teardown_calls = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&teardown_calls);
    let app =
        WireframeApp::<RejectingSerializer, (), Envelope>::with_serializer(RejectingSerializer)?
            .route_response(ROUTE, reply_handler(b"unreachable".to_vec()))?;
    let prepared_app = teardown_app(app, calls)?;
    let prepared = prepared_app
        .prepare()
        .await
        .map_err(|error| format!("prepare failed: {error}"))?;
    let stream = ScriptedStream::new(request_wire()?, usize::MAX);
    let captured_handle = stream.captured_handle();

    let error = prepared
        .handle_connection_result(stream)
        .await
        .expect_err("a serializer rejection must fail the send");
    assert_that!(error.to_string(), contains_substring("serialization error"));
    assert_that!(
        &captured_snapshot(&captured_handle),
        eq(&Vec::<u8>::new()),
        "a rejecting serializer writes nothing"
    );
    assert_that!(
        teardown_calls.load(Ordering::SeqCst),
        eq(1usize),
        "teardown must run exactly once after the serializer rejection"
    );
    Ok(())
}
