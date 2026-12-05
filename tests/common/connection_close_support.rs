//! Harness for the connection close end-to-end tests.
//!
//! The close tests all need the same pieces: an application whose connections
//! are reachable through a shared registry and counted at teardown, a client
//! that speaks the default length-delimited framing, and assertions for "the
//! peer read this frame and then the end of the stream". They live here so
//! each test states only the close it exercises.

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use bytes::{BufMut, Bytes, BytesMut};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    time::{Instant, sleep, timeout},
};
use wireframe::{
    app::{Envelope, Packet, WireframeApp},
    codec::LengthDelimitedFrameCodec,
    serializer::{BincodeSerializer, Serializer},
    session::SessionRegistry,
};
use wireframe_testing::TestResult;

#[path = "server_push_support.rs"]
mod push_support;

pub use push_support::{
    EVENT_TIMEOUT,
    PushTestProtocol,
    only_connection,
    read_frame,
    spawn_server,
    stop,
    wait_until_registry_empty,
};

/// Largest frame the fixture's codec accepts unless a test asks for more.
const DEFAULT_MAX_FRAME_LENGTH: usize = 64 * 1024;

/// Deadline generous enough that a healthy graceful close never reaches it.
pub const DRAIN_DEADLINE: Duration = Duration::from_secs(30);

/// An application under test and the observations its connections leave.
pub struct CloseFixture {
    /// Registry every connection of the application publishes its handle to.
    pub registry: Arc<SessionRegistry<Bytes>>,
    /// Protocol recording each connection's identifier and push handle.
    pub protocol: PushTestProtocol,
    /// Number of times the application teardown hook has run.
    pub teardowns: Arc<AtomicUsize>,
}

impl CloseFixture {
    /// Build the observations and the application that records into them.
    ///
    /// # Errors
    ///
    /// Returns the builder error raised while registering the lifecycle hooks.
    pub fn new() -> TestResult<(Self, WireframeApp)> {
        Self::with_max_frame_length(DEFAULT_MAX_FRAME_LENGTH)
    }

    /// Build the fixture with a codec that accepts frames up to
    /// `max_frame_length` bytes.
    ///
    /// The codec is installed first, because replacing it discards the
    /// protocol a builder already holds.
    ///
    /// # Errors
    ///
    /// Returns the builder error raised while registering the lifecycle hooks.
    pub fn with_max_frame_length(max_frame_length: usize) -> TestResult<(Self, WireframeApp)> {
        let registry = Arc::new(SessionRegistry::<Bytes>::new());
        let protocol = PushTestProtocol::new();
        let teardowns = Arc::new(AtomicUsize::new(0));
        let teardown_calls = Arc::clone(&teardowns);
        // The default app fixes the codec type the replacement is built from.
        let default_app: WireframeApp = WireframeApp::default();
        let app = default_app
            .with_codec(LengthDelimitedFrameCodec::new(max_frame_length))
            .with_protocol(protocol.clone())
            .with_session_registry(Arc::clone(&registry))
            .on_connection_setup(|| async {})?
            .on_connection_teardown(move |()| {
                let calls = Arc::clone(&teardown_calls);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                }
            })?;
        Ok((
            Self {
                registry,
                protocol,
                teardowns,
            },
            app,
        ))
    }

    /// Wait until teardown has run `expected` times, then confirm it ran no
    /// more often than that.
    ///
    /// # Errors
    ///
    /// Returns an error when teardown does not reach, or overshoots, the count.
    pub async fn expect_teardowns(&self, expected: usize) -> TestResult {
        let deadline = Instant::now() + EVENT_TIMEOUT;
        while self.teardowns.load(Ordering::SeqCst) < expected {
            if Instant::now() >= deadline {
                return Err(format!(
                    "teardown ran {} times, expected {expected}",
                    self.teardowns.load(Ordering::SeqCst)
                )
                .into());
            }
            sleep(Duration::from_millis(5)).await;
        }
        // A second teardown would be scheduled by the same task that ran the
        // first, so a short settle is enough to expose it.
        sleep(Duration::from_millis(50)).await;
        let observed = self.teardowns.load(Ordering::SeqCst);
        if observed == expected {
            Ok(())
        } else {
            Err(format!("teardown ran {observed} times, expected exactly {expected}").into())
        }
    }
}

/// Send one request envelope for `route` as a length-delimited frame.
///
/// # Errors
///
/// Returns an error when the envelope cannot be encoded or written.
pub async fn send_request<W>(stream: &mut W, route: u32, payload: &[u8]) -> TestResult
where
    W: AsyncWrite + Unpin,
{
    let envelope = Envelope::new(route, Some(1), payload.to_vec());
    let body = BincodeSerializer
        .serialize(&envelope)
        .map_err(|error| format!("serialize request: {error}"))?;
    let length = u32::try_from(body.len())?;
    // `put_u32` writes the big-endian length the codec expects.
    let mut framed = BytesMut::with_capacity(4 + body.len());
    framed.put_u32(length);
    framed.extend_from_slice(&body);
    stream.write_all(&framed).await?;
    Ok(())
}

/// Read one frame and decode it as a reply envelope, returning its payload.
///
/// # Errors
///
/// Returns an error when no frame arrives in time or it is not an envelope.
pub async fn read_reply<R>(stream: &mut R) -> TestResult<Vec<u8>>
where
    R: AsyncRead + Unpin,
{
    let frame = timeout(EVENT_TIMEOUT, read_frame(stream))
        .await
        .map_err(|_| "no reply frame arrived in time")??;
    decode_reply(&frame)
}

/// Decode one frame as a reply envelope, returning its payload.
///
/// # Errors
///
/// Returns an error when the frame is not exactly one encoded envelope.
pub fn decode_reply(frame: &[u8]) -> TestResult<Vec<u8>> {
    let (envelope, consumed) = BincodeSerializer
        .deserialize::<Envelope>(frame)
        .map_err(|error| format!("decode reply: {error}"))?;
    if consumed != frame.len() {
        return Err(format!(
            "reply frame carries {} bytes, but its envelope ends after {consumed}",
            frame.len()
        )
        .into());
    }
    Ok(envelope.into_parts().into_payload())
}

/// Read one pushed frame and require it to carry `expected`.
///
/// # Errors
///
/// Returns an error when no frame arrives in time or its payload differs.
pub async fn expect_frame<R>(stream: &mut R, expected: &[u8]) -> TestResult
where
    R: AsyncRead + Unpin,
{
    let frame = timeout(EVENT_TIMEOUT, read_frame(stream))
        .await
        .map_err(|_| "no pushed frame arrived in time")??;
    if frame == expected {
        Ok(())
    } else {
        Err(format!("peer read {frame:?}, expected {expected:?}").into())
    }
}

/// Require the next read to report a clean end of stream.
///
/// # Errors
///
/// Returns an error when the stream stays open, fails, or yields more data.
pub async fn expect_end_of_stream<R>(stream: &mut R) -> TestResult
where
    R: AsyncRead + Unpin,
{
    let mut buffer = [0u8; 64];
    let read = timeout(EVENT_TIMEOUT, stream.read(&mut buffer))
        .await
        .map_err(|_| "the server left the connection open")??;
    if read == 0 {
        Ok(())
    } else {
        let unexpected = buffer.get(..read).unwrap_or_default();
        Err(format!("peer read {unexpected:?} where the stream should have ended").into())
    }
}
