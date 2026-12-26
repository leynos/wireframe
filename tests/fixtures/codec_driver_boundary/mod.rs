//! `CodecDriverBoundaryWorld` fixture for the codec-driver boundary scenarios.
//!
//! Each scenario drives the production server or client over a real socket or
//! a scripted stream and compares wire bytes with layouts built by hand. The
//! assertions live on the world so the steps stay one call each, and every
//! fallible operation reports through [`TestResult`].

mod assertions;
mod support;

use std::{
    net::SocketAddr,
    sync::{Arc, Mutex, atomic::Ordering},
};

use bytes::Bytes;
use rstest::fixture;
use support::{
    CLIENT_REQUEST,
    CORRELATION,
    PUSH_PAYLOAD,
    PushOnSetupProtocol,
    REPLY_PAYLOAD,
    ROUTE,
    RecordingHookProtocol,
    RejectingSerializer,
    STREAM_BODY,
    STREAM_CHUNK,
    STREAM_HEADER,
    ScriptedStream,
    fragmentation,
    lock,
    reply_handler,
};
use tokio::{
    io::AsyncWriteExt,
    net::{TcpListener, TcpStream},
    task::JoinHandle,
    time::timeout,
};
use wireframe::{
    app::{Envelope, PreparedApp, WireframeApp},
    client::{SendStreamingConfig, WireframeClient},
    codec::{FrameCodec, examples::FixedHeaderFrameCodec},
    fragment::{
        FragmentHeader,
        FragmentIndex,
        MessageId,
        decode_fragment_payload,
        encode_fragment_payload,
    },
    frame::FrameMetadata,
    message::{DecodeWith, EncodeWith},
    serializer::{BincodeSerializer, MessageCompatibilitySerializer, Serializer},
    server::ServerShutdown,
};
use wireframe_testing::TestError;
pub use wireframe_testing::TestResult;

#[path = "../../common/boundary_harness.rs"]
mod boundary_harness;

use boundary_harness::{
    EVENT_TIMEOUT,
    FIXED_HEADER_LEN,
    ReadFrame,
    encode_default_frame,
    encode_fixed_header_frame,
    parse_fixed_header,
    read_default_frame_or_eof,
    read_fixed_frame_or_eof,
    read_n_or_eof,
    serialize_envelope,
    spawn_server,
    stop,
};

/// Running server address and shutdown handle.
struct RunningServer {
    /// Address the test client connects to.
    addr: SocketAddr,
    /// Shutdown handle used to drain the server during teardown.
    shutdown: ServerShutdown,
}

/// Codec the running server installs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ServerKind {
    /// The default four-byte length-delimited codec.
    Default,
    /// The fixed-header example codec.
    FixedHeader,
}

/// Outcome of reading the first reply byte from a failing connection.
enum ReplyObservation {
    /// No read has been attempted yet.
    NotRead,
    /// The peer closed cleanly before sending a byte.
    Closed,
    /// The read returned these bytes.
    Received(Vec<u8>),
}

/// Behavioural world for the codec-driver boundary scenarios.
pub struct CodecDriverBoundaryWorld {
    /// Runtime that drives async world methods from synchronous steps.
    runtime: tokio::runtime::Runtime,
    /// Server running for the current scenario, if any.
    server: Option<RunningServer>,
    /// Codec layout the running server uses.
    kind: ServerKind,
    /// Frames observed by the recording hook.
    observed: Arc<Mutex<Vec<Vec<u8>>>>,
    /// Reply frame read by the client.
    reply: Option<ReadFrame>,
    /// Expected serialized reply envelope.
    reply_serialized: Option<Vec<u8>>,
    /// First byte (or clean close) read from a failing connection.
    reply_bytes: ReplyObservation,
    /// Fragment index and final flag for each received fragment.
    fragment_records: Vec<(u32, bool)>,
    /// Push frame read during connection setup.
    pushed: Option<ReadFrame>,
    /// Prepared application whose connection run fails a write.
    prepared: Option<PreparedApp<BincodeSerializer, (), Envelope>>,
    /// Bytes captured before the scripted write failure.
    stream_captured: Option<Vec<u8>>,
    /// Number of write attempts the scripted stream observed.
    stream_attempts: Option<usize>,
    /// Error text reported by the failing connection.
    stream_error: Option<String>,
    /// Expected wire bytes of the first fragment frame.
    expected_first_fragment: Option<Vec<u8>>,
    /// Raw peer address for the client streaming scenario.
    client_addr: Option<SocketAddr>,
    /// Raw peer task recording the client frames.
    peer_task: Option<JoinHandle<TestResult<Vec<ReadFrame>>>>,
    /// Frames the raw peer read from the client.
    client_frames: Option<Vec<ReadFrame>>,
}

impl Drop for CodecDriverBoundaryWorld {
    fn drop(&mut self) {
        if let Some(server) = self.server.take() {
            let _stop = self.runtime.block_on(stop(&server.shutdown));
        }
    }
}

/// Build the codec-driver boundary scenario world.
///
/// # Errors
///
/// Returns an error when the Tokio runtime cannot be created.
#[fixture]
pub fn codec_driver_boundary_world() -> TestResult<CodecDriverBoundaryWorld> {
    let runtime = tokio::runtime::Runtime::new()
        .map_err(|error| format!("codec boundary fixture setup failed: {error}"))?;
    Ok(CodecDriverBoundaryWorld {
        runtime,
        server: None,
        kind: ServerKind::Default,
        observed: Arc::new(Mutex::new(Vec::new())),
        reply: None,
        reply_serialized: None,
        reply_bytes: ReplyObservation::NotRead,
        fragment_records: Vec::new(),
        pushed: None,
        prepared: None,
        stream_captured: None,
        stream_attempts: None,
        stream_error: None,
        expected_first_fragment: None,
        client_addr: None,
        peer_task: None,
        client_frames: None,
    })
}

/// Result type steps return.
fn ensure(condition: bool, message: impl Into<String>) -> TestResult<()> {
    if condition {
        Ok(())
    } else {
        Err(TestError::Msg(message.into()))
    }
}

impl CodecDriverBoundaryWorld {
    /// Runtime handle for driving async world methods from synchronous steps.
    #[must_use]
    pub(crate) fn handle(&self) -> tokio::runtime::Handle { self.runtime.handle().clone() }

    /// Stop any owned server and propagate drain failures.
    ///
    /// # Errors
    ///
    /// Returns an error when the server does not finish draining after a stop
    /// request.
    pub(crate) fn finish(&mut self) -> TestResult<()> {
        let Some(server) = self.server.take() else {
            return Ok(());
        };
        self.runtime.block_on(stop(&server.shutdown))
    }

    /// Return the running server's address.
    fn server_addr(&self) -> TestResult<SocketAddr> {
        self.server
            .as_ref()
            .map(|server| server.addr)
            .ok_or_else(|| TestError::Msg("no server is running".into()))
    }

    /// Install a server for `app` and remember the codec layout it uses.
    async fn install_server<Ser, Codec>(
        &mut self,
        app: WireframeApp<Ser, (), Envelope, Codec>,
        kind: ServerKind,
    ) -> TestResult<()>
    where
        Ser: Serializer
            + FrameMetadata<Frame = Envelope>
            + MessageCompatibilitySerializer
            + Send
            + Sync
            + 'static,
        Codec: FrameCodec,
        Envelope: DecodeWith<Ser> + EncodeWith<Ser>,
    {
        let (addr, shutdown) = spawn_server(app).await?;
        self.server = Some(RunningServer { addr, shutdown });
        self.kind = kind;
        Ok(())
    }

    /// Bind a raw peer that reads the client's request and two stream frames.
    pub(crate) async fn start_raw_byte_peer(&mut self) -> TestResult<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        self.client_addr = Some(listener.local_addr()?);
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener
                .accept()
                .await
                .map_err(|error| format!("peer accept failed: {error}"))?;
            let mut frames = Vec::new();
            for _ in 0..3 {
                let frame = read_default_frame_or_eof(&mut stream)
                    .await?
                    .ok_or("the client closed before writing all three frames")?;
                frames.push(frame);
            }
            Ok(frames)
        });
        self.peer_task = Some(task);
        Ok(())
    }

    /// Send one request on a raw socket and read one reply frame.
    pub(crate) async fn send_request_and_read_reply(&mut self) -> TestResult<()> {
        let addr = self.server_addr()?;
        let mut client = TcpStream::connect(addr).await?;
        let serialized = serialize_envelope(ROUTE, Some(CORRELATION), b"request")?;
        let request = match self.kind {
            ServerKind::Default => encode_default_frame(&serialized)?,
            ServerKind::FixedHeader => encode_fixed_header_frame(&serialized, 0)?,
        };
        timeout(EVENT_TIMEOUT, client.write_all(&request)).await??;
        let frame = match self.kind {
            ServerKind::Default => read_default_frame_or_eof(&mut client).await?,
            ServerKind::FixedHeader => read_fixed_frame_or_eof(&mut client).await?,
        };
        self.reply = Some(frame.ok_or("the server closed before sending its reply")?);
        Ok(())
    }

    /// Send one request and read fragments until the final one arrives.
    pub(crate) async fn send_request_and_read_fragments(&mut self) -> TestResult<()> {
        let addr = self.server_addr()?;
        let mut client = TcpStream::connect(addr).await?;
        let request =
            encode_default_frame(&serialize_envelope(ROUTE, Some(CORRELATION), b"request")?)?;
        timeout(EVENT_TIMEOUT, client.write_all(&request)).await??;
        let mut records = Vec::new();
        loop {
            let frame = read_default_frame_or_eof(&mut client)
                .await?
                .ok_or("the server closed before the final fragment")?;
            let (envelope, consumed) = BincodeSerializer.deserialize::<Envelope>(&frame.payload)?;
            ensure(
                consumed == frame.payload.len(),
                "each frame must carry exactly one envelope",
            )?;
            let (header, _) = decode_fragment_payload(envelope.payload_bytes())?
                .ok_or("a fragmented reply must carry a fragment header")?;
            let is_last = header.is_last_fragment();
            records.push((header.fragment_index().get(), is_last));
            if is_last {
                break;
            }
        }
        self.fragment_records = records;
        Ok(())
    }

    /// Connect and read the frame the server pushed during setup.
    pub(crate) async fn connect_and_read_one_frame(&mut self) -> TestResult<()> {
        let addr = self.server_addr()?;
        let mut client = TcpStream::connect(addr).await?;
        self.pushed = Some(
            read_default_frame_or_eof(&mut client)
                .await?
                .ok_or("the pushed frame did not arrive")?,
        );
        Ok(())
    }

    /// Send one request and read until the peer closes.
    pub(crate) async fn send_request_and_read_to_close(&mut self) -> TestResult<()> {
        let addr = self.server_addr()?;
        let mut client = TcpStream::connect(addr).await?;
        let request =
            encode_default_frame(&serialize_envelope(ROUTE, Some(CORRELATION), b"request")?)?;
        timeout(EVENT_TIMEOUT, client.write_all(&request)).await??;
        self.reply_bytes = read_n_or_eof(&mut client, 1)
            .await?
            .map_or(ReplyObservation::Closed, ReplyObservation::Received);
        Ok(())
    }

    /// Drive the prepared connection whose second write attempt fails.
    pub(crate) async fn reply_from_failing_stream(&mut self) -> TestResult<()> {
        let prepared = self
            .prepared
            .take()
            .ok_or("no prepared connection is available")?;
        let request =
            encode_default_frame(&serialize_envelope(ROUTE, Some(CORRELATION), b"request")?)?;
        let stream = ScriptedStream::new(request);
        let captured = stream.captured_handle();
        let attempts = stream.attempts_handle();
        let result = prepared.handle_connection_result(stream).await;
        self.stream_captured = Some(lock(&captured).clone());
        self.stream_attempts = Some(attempts.load(Ordering::SeqCst));
        self.stream_error = result.err().map(|error| error.to_string());
        Ok(())
    }

    /// Send one request and a two-chunk streaming body from a default client.
    pub(crate) async fn send_client_request_and_stream(&mut self) -> TestResult<()> {
        let addr = self
            .client_addr
            .ok_or_else(|| TestError::Msg("no raw peer address".into()))?;
        let mut client = WireframeClient::builder().connect(addr).await?;
        client
            .send(&Envelope::new(
                ROUTE,
                Some(CORRELATION),
                CLIENT_REQUEST.to_vec(),
            ))
            .await?;
        let _outcome = client
            .send_streaming(
                STREAM_HEADER,
                STREAM_BODY,
                SendStreamingConfig::default().with_chunk_size(STREAM_CHUNK),
            )
            .await?;
        drop(client);
        let task = self
            .peer_task
            .take()
            .ok_or_else(|| TestError::Msg("no peer task is running".into()))?;
        self.client_frames = Some(timeout(EVENT_TIMEOUT, task).await???);
        Ok(())
    }
}
