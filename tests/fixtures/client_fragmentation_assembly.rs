//! `ClientFragmentationAssemblyWorld` fixture for client fragmentation BDD tests.

use std::{
    io,
    net::SocketAddr,
    num::NonZeroUsize,
    sync::{Arc, atomic::AtomicUsize},
    time::Duration,
};

use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use rstest::fixture;
use tokio::net::TcpListener;
use tokio_util::codec::{Framed, LengthDelimitedCodec};
use wireframe::{
    byte_order::{read_network_u32, write_network_u32},
    client::{
        ChunkInfo,
        ClientError,
        SendStreamingConfig,
        WireframeClient,
        WireframeClientBuilder,
    },
    fragment::FragmentationConfig,
    message_assembler::{FrameSequence, MessageKey},
    rewind_stream::RewindStream,
    serializer::{BincodeSerializer, Serializer},
    test_helpers::{
        ServerTaskGuard,
        TestAssembler,
        continuation_frame_payload,
        first_frame_payload,
    },
};
use wireframe_testing::{
    CommonTestApp,
    CommonTestEnvelope,
    TestResult,
    echo_handler,
    spawn_wireframe_pair,
};

/// Client type shared by the raw-server scenarios.
type WorldClient = WireframeClient<BincodeSerializer, RewindStream<tokio::net::TcpStream>>;

/// What the scripted loopback server should do after accepting.
enum RawMode {
    /// Write these frames, optionally holding the connection open.
    Write {
        /// Serialized envelopes to write in order.
        frames: Vec<Vec<u8>>,
        /// Whether to keep the connection open after flushing.
        hold_open: bool,
    },
    /// Read frames until the client disconnects.
    Receive,
}

/// Loopback server; `collect_server_frames` or the world's `Drop` reaps it.
pub(super) struct RawServer {
    /// Address the client connects to.
    pub(super) addr: SocketAddr,
    /// Guarded task reading frames, or holding the connection open.
    pub(super) handle: ServerTaskGuard<io::Result<Vec<Vec<u8>>>>,
}

/// Mutable test world for the client fragmentation scenarios.
pub struct ClientFragmentationAssemblyWorld {
    pub(super) runtime: Option<tokio::runtime::Runtime>,
    pair: Option<wireframe_testing::WireframePair>,
    pub(super) server: Option<RawServer>,
    client: Option<WorldClient>,
    reply: Option<CommonTestEnvelope>,
    error: Option<ClientError>,
    received_frames: Vec<Vec<u8>>,
    frames_sent: Option<u64>,
    generated_header_budget: usize,
}

impl std::fmt::Debug for ClientFragmentationAssemblyWorld {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientFragmentationAssemblyWorld")
            .field("frames_sent", &self.frames_sent)
            .finish_non_exhaustive()
    }
}

impl Drop for ClientFragmentationAssemblyWorld {
    /// Drop the client, then abort and await any remaining raw server task.
    ///
    /// `Drop` cannot report a panicking server, so the outcome is discarded.
    fn drop(&mut self) {
        self.client.take();
        if let (Some(server), Some(runtime)) = (self.server.take(), self.runtime.as_ref()) {
            let _cleanup = runtime.block_on(server.handle.abort_and_join());
        }
        if let (Some(mut pair), Some(runtime)) = (self.pair.take(), self.runtime.as_ref()) {
            drop(runtime.block_on(pair.shutdown()));
        }
    }
}

/// Fixture for `ClientFragmentationAssemblyWorld`.
///
/// # Errors
///
/// Returns an error if the Tokio runtime cannot be created.
#[fixture]
#[rustfmt::skip]
pub fn client_fragmentation_assembly_world() -> TestResult<ClientFragmentationAssemblyWorld> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()
        .map_err(|error| format!("client fragmentation fixture setup failed: {error}"))?;
    Ok(ClientFragmentationAssemblyWorld {
        runtime: Some(runtime), pair: None, server: None, client: None, reply: None,
        error: None, received_frames: Vec::new(), frames_sent: None, generated_header_budget: 0,
    })
}

impl ClientFragmentationAssemblyWorld {
    /// Run a future on the world's runtime, restoring it before a panic resumes.
    pub fn block_on<T>(
        &mut self,
        f: impl for<'a> FnOnce(
            &'a mut Self,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = T> + 'a>>,
    ) -> TestResult<T> {
        let runtime = self.runtime.take().ok_or("runtime unavailable")?;
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| runtime.block_on(f(self))));
        self.runtime = Some(runtime);
        Ok(result.unwrap_or_else(|payload| std::panic::resume_unwind(payload)))
    }

    /// Start a fragmenting echo server and a fragmenting client.
    pub async fn start_fragmenting_pair(&mut self) -> TestResult {
        if let Some(mut previous) = self.pair.take() {
            previous.shutdown().await?;
        }
        let counter = Arc::new(AtomicUsize::new(0));
        let handler = echo_handler(&counter);
        let factory = move || -> TestResult<CommonTestApp> {
            let app = CommonTestApp::new()?;
            Ok(app.route(1, handler.clone())?.enable_fragmentation())
        };
        let pair =
            spawn_wireframe_pair(factory, WireframeClientBuilder::enable_fragmentation).await?;
        self.pair = Some(pair);
        Ok(())
    }

    /// Call the fragmenting echo server with a payload of `size` bytes.
    pub async fn call_with_payload(&mut self, size: usize) -> TestResult {
        let pair = self
            .pair
            .as_mut()
            .ok_or("fragmenting pair is not running")?;
        let request = CommonTestEnvelope::new(1, Some(7), vec![0x5a; size]);
        self.reply = Some(pair.client_mut()?.call(&request).await?);
        Ok(())
    }

    /// Verify that the reply carried the expected payload.
    pub fn verify_reply_payload(&self, size: usize) -> TestResult {
        let reply = self.reply.as_ref().ok_or("no reply was recorded")?;
        if reply.payload.len() != size {
            return Err(format!(
                "expected a {size}-byte reply, got {} bytes",
                reply.payload.len()
            )
            .into());
        }
        if reply.payload != vec![0x5a; size] {
            return Err("the reassembled reply payload does not match the request".into());
        }
        Ok(())
    }

    /// Start a scripted server that writes the test protocol's two-frame reply.
    pub async fn start_two_frame_server(&mut self) -> TestResult {
        let first = first_frame_payload(MessageKey(1), b"hello ", false, Some(11))?;
        let last = continuation_frame_payload(MessageKey(1), FrameSequence(1), b"world", true)?;
        let frames = vec![
            Self::encode_envelope(1, first)?,
            Self::encode_envelope(1, last)?,
        ];
        self.start_raw_server(RawMode::Write {
            frames,
            hold_open: false,
        })
        .await
    }

    /// Start a scripted server that writes only an incomplete first frame.
    pub async fn start_first_frame_only_server(&mut self) -> TestResult {
        let first = first_frame_payload(MessageKey(1), b"hello ", false, Some(11))?;
        self.start_raw_server(RawMode::Write {
            frames: vec![Self::encode_envelope(1, first)?],
            hold_open: true,
        })
        .await
    }

    /// Start a server that collects frames until the client disconnects.
    pub async fn start_receiving_server(&mut self) -> TestResult {
        self.start_raw_server(RawMode::Receive).await
    }

    /// Connect a raw client with the test assembler and optional bounds.
    pub async fn connect_assembler(&mut self, config: Option<FragmentationConfig>) -> TestResult {
        let addr = self.server.as_ref().ok_or("server is not running")?.addr;
        let mut builder = WireframeClient::builder().with_message_assembler(TestAssembler);
        if let Some(limits) = config {
            builder = builder.fragmentation(Some(limits));
        }
        self.client = Some(builder.connect(addr).await?);
        Ok(())
    }

    /// Connect a plain client with a declared generated-header budget.
    pub async fn connect_generated_header_client(&mut self, header_len: usize) -> TestResult {
        self.generated_header_budget = header_len;
        let addr = self.server.as_ref().ok_or("server is not running")?.addr;
        self.client = Some(WireframeClient::builder().connect(addr).await?);
        Ok(())
    }

    /// Receive one message with the assembling client, recording the result.
    pub async fn receive_one(&mut self) -> TestResult {
        let client = self.client.as_mut().ok_or("client is not connected")?;
        match client.receive::<CommonTestEnvelope>().await {
            Ok(reply) => self.reply = Some(reply),
            Err(error) => self.error = Some(error),
        }
        Ok(())
    }

    /// Verify the assembled body of the recorded reply.
    pub fn verify_assembled_body(&self) -> TestResult {
        let reply = self.reply.as_ref().ok_or("no reply was recorded")?;
        if reply.payload != b"hello world" {
            return Err(format!("unexpected assembled body: {:?}", reply.payload).into());
        }
        Ok(())
    }

    /// Verify that the last receive failed with an assembly timeout.
    pub fn verify_assembly_timeout(&self) -> TestResult {
        match self.error.as_ref() {
            Some(ClientError::AssemblyTimeout { .. }) => Ok(()),
            Some(other) => Err(format!("expected an assembly timeout, got {other:?}").into()),
            None => Err("expected an error but the receive succeeded".into()),
        }
    }

    /// Stream `size` bytes in `chunk`-sized frames with generated headers.
    pub async fn stream_with_generated_headers(&mut self, size: usize, chunk: usize) -> TestResult {
        let client = self.client.as_mut().ok_or("client is not connected")?;
        let header_budget = self.generated_header_budget;
        let mut header_for = move |info: ChunkInfo| {
            let len = u32::try_from(info.len()).unwrap_or(u32::MAX);
            let mut header = Vec::with_capacity(5);
            header.extend_from_slice(&write_network_u32(len));
            header.push(u8::from(info.is_last()));
            header
        };
        let config = SendStreamingConfig::default()
            .with_chunk_size(chunk)
            .with_max_header_len(header_budget);
        let body = vec![0x33_u8; size];
        let outcome = client
            .send_streaming_with_header(&mut header_for, &body[..], config)
            .await?;
        self.frames_sent = Some(outcome.frames_sent());
        Ok(())
    }

    /// Drop the client and collect the frames the server received.
    pub async fn collect_server_frames(&mut self) -> TestResult {
        self.client.take();
        let Some(server) = self.server.take() else {
            return Err("server is not running".into());
        };
        self.received_frames = server
            .handle
            .join()
            .await
            .map_err(|error| format!("server task panicked: {error}"))??;
        Ok(())
    }

    /// Verify how many generated-header frames were received.
    pub fn verify_generated_frame_count(&self, expected: usize) -> TestResult {
        if self.received_frames.len() != expected {
            return Err(format!(
                "expected {expected} frames, got {}",
                self.received_frames.len()
            )
            .into());
        }
        if self.frames_sent != Some(u64::try_from(expected)?) {
            return Err("the client outcome disagrees with the received frames".into());
        }
        Ok(())
    }

    /// Verify each generated header declares its length and final flag.
    pub fn verify_generated_headers(&self) -> TestResult {
        for (index, frame) in self.received_frames.iter().enumerate() {
            let len_bytes: [u8; 4] = frame
                .get(..4)
                .and_then(|slice| <[u8; 4]>::try_from(slice).ok())
                .ok_or("frame is missing its length prefix")?;
            let declared = usize::try_from(read_network_u32(len_bytes))?;
            let is_last = frame.get(4).copied().ok_or("frame is missing its flag")? == 1;
            let body = frame.get(5..).ok_or("frame is missing its body")?;
            if declared != body.len() {
                return Err(format!(
                    "frame {index} declares {declared} bytes but carries {}",
                    body.len()
                )
                .into());
            }
            let expected_last = index + 1 == self.received_frames.len();
            if is_last != expected_last {
                return Err(format!("frame {index} has final flag {is_last}").into());
            }
        }
        Ok(())
    }

    /// Serialize a test envelope carrying `payload`.
    fn encode_envelope(correlation_id: u64, payload: Vec<u8>) -> TestResult<Vec<u8>> {
        let envelope = CommonTestEnvelope::new(1, Some(correlation_id), payload);
        Ok(BincodeSerializer.serialize(&envelope)?)
    }

    /// Bind a loopback listener and start the scripted server.
    async fn start_raw_server(&mut self, mode: RawMode) -> TestResult {
        if let Some(previous) = self.server.take()
            && let Some(Err(error)) = previous.handle.abort_and_join().await?
        {
            return Err(format!("previous raw server failed: {error}").into());
        }
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let guard = ServerTaskGuard::new(tokio::spawn(run_raw_server(listener, mode)));
        self.server = Some(RawServer {
            addr,
            handle: guard,
        });
        Ok(())
    }
}

/// Drive one scripted server connection.
///
/// The returned frames are empty for a writing server; a receiving server
/// returns everything it read before the client disconnected.
async fn run_raw_server(listener: TcpListener, mode: RawMode) -> io::Result<Vec<Vec<u8>>> {
    let (tcp, _peer) = listener.accept().await?;
    let mut transport = Framed::new(tcp, LengthDelimitedCodec::new());
    match mode {
        RawMode::Write { frames, hold_open } => {
            for frame in frames {
                // `SinkExt::send` flushes, so each frame is on the wire before
                // the next loop iteration.
                transport.send(Bytes::from(frame)).await?;
            }
            if hold_open {
                // Keep the connection open until the fixture is dropped. A
                // pending future is cancelled immediately on abort, unlike a
                // long sleep that would delay teardown.
                std::future::pending::<()>().await;
            }
            Ok(Vec::new())
        }
        RawMode::Receive => {
            let mut collected = Vec::new();
            while let Some(frame) = transport.next().await {
                collected.push(frame?.to_vec());
            }
            Ok(collected)
        }
    }
}

/// Build a bounded fragmentation configuration for the timeout scenario.
///
/// # Errors
///
/// Returns an error if the frame budget cannot carry fragments.
pub fn timeout_config() -> TestResult<FragmentationConfig> {
    FragmentationConfig::for_frame_budget(
        128,
        NonZeroUsize::new(4096).ok_or("non-zero message bound")?,
        Duration::from_millis(50),
    )
    .ok_or_else(|| "the frame budget must exceed fragmentation overhead".into())
}
