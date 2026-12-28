//! Scenario step methods for the native adapter world.
//!
//! The step bindings use these methods to start either toy server, exchange
//! fixture bytes with its peer and check replies or connection closure.

use std::{net::SocketAddr, sync::Arc};

use bytes::BytesMut;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};
use wireframe::{
    adapter::{Decoded, NativeDecoder},
    preamble::Preamble,
    server::{AppFactory, Unbound, WireframeServer},
};
use wireframe_testing::{TestResult, spawn_wireframe_server};
use wireframe_toys::{
    hotline::{
        frame::{TRANSACTION_HEADER_LEN, TransactionHeader},
        framing::HotlineDecoder,
        server::hotline_toy,
    },
    modbus::{
        handler::{ModbusHandler, ModbusObservation, ModbusObserver},
        server::{modbus_toy, modbus_toy_with},
    },
};

use super::{HotlineFrame, IO_TIMEOUT, NativeAdapterWorld, SILENCE_WINDOW, fixture};

impl NativeAdapterWorld {
    /// Start any toy server on a fresh loopback connection.
    async fn start<F, T>(&mut self, server: WireframeServer<F, T, Unbound>) -> TestResult
    where
        F: AppFactory,
        T: Preamble,
    {
        let running = spawn_wireframe_server(server).await?;
        let stream = timeout(IO_TIMEOUT, TcpStream::connect(running.local_addr())).await??;
        self.peer_addr = Some(stream.local_addr()?);
        self.stream = Some(stream);
        self.server = Some(running);
        Ok(())
    }

    /// Start the default Modbus toy server.
    ///
    /// # Errors
    ///
    /// Returns an error if the server cannot be configured or bound.
    pub async fn start_modbus(&mut self) -> TestResult {
        let server = modbus_toy().map_err(|error| error.to_string())?;
        self.start(server).await
    }

    /// Start the Modbus toy server with a recording handler.
    ///
    /// # Errors
    ///
    /// Returns an error if the server cannot be configured or bound.
    pub async fn start_modbus_recording(&mut self) -> TestResult {
        let concrete = Arc::clone(&self.observer);
        let observer: Arc<dyn ModbusObserver> = concrete;
        let handler = ModbusHandler::with_observer(observer);
        let server = modbus_toy_with(handler).map_err(|error| error.to_string())?;
        self.start(server).await
    }

    /// Start the Hotline toy server and complete the handshake.
    ///
    /// # Errors
    ///
    /// Returns an error if the handshake reply differs from the fixture.
    pub async fn start_hotline(&mut self) -> TestResult {
        self.start(hotline_toy()).await?;
        self.send_fixture("hotline/fx_hl_01_handshake.hex").await?;
        let expected = fixture("hotline/fx_hl_01_reply.hex")?;
        self.read_reply(expected.len()).await?;
        self.assert_last_reply_fixture("hotline/fx_hl_01_reply.hex")
    }

    /// Send a request fixture and read a reply fixture's length.
    ///
    /// # Errors
    ///
    /// Returns an error if either fixture cannot be read or exchanged.
    pub async fn exchange_fixture(&mut self, request: &str, reply: &str) -> TestResult {
        let len = fixture(reply)?.len();
        self.send_fixture(request).await?;
        self.read_reply(len).await
    }

    /// Return the peer address recorded when the connection opened.
    #[must_use]
    pub const fn peer_addr(&self) -> Option<SocketAddr> { self.peer_addr }

    /// Borrow the peer stream or report why it is missing.
    fn peer(&mut self) -> TestResult<&mut TcpStream> {
        self.stream
            .as_mut()
            .ok_or_else(|| "peer connection is not open".into())
    }

    /// Send the bytes of a fixture.
    ///
    /// # Errors
    ///
    /// Returns an error if the fixture cannot be read or written.
    pub async fn send_fixture(&mut self, relative: &str) -> TestResult {
        let bytes = fixture(relative)?;
        self.send_bytes(&bytes).await
    }

    /// Write and flush `bytes` within the shared deadline.
    ///
    /// # Errors
    ///
    /// Returns an error if the write fails or times out.
    pub async fn send_bytes(&mut self, bytes: &[u8]) -> TestResult {
        let stream = self.peer()?;
        timeout(IO_TIMEOUT, async {
            stream.write_all(bytes).await?;
            stream.flush().await
        })
        .await??;
        Ok(())
    }

    /// Read exactly `len` bytes into the reply list.
    ///
    /// # Errors
    ///
    /// Returns an error if the read fails or times out.
    pub async fn read_reply(&mut self, len: usize) -> TestResult {
        let stream = self.peer()?;
        let mut buf = vec![0_u8; len];
        timeout(IO_TIMEOUT, stream.read_exact(&mut buf)).await??;
        self.replies.push(buf);
        Ok(())
    }

    /// Read until the peer closes the connection.
    ///
    /// # Errors
    ///
    /// Returns an error if the read fails or times out.
    pub async fn read_to_close(&mut self) -> TestResult {
        let stream = self.peer()?;
        let mut buf = Vec::new();
        timeout(IO_TIMEOUT, stream.read_to_end(&mut buf)).await??;
        self.closed_output = Some(buf);
        Ok(())
    }

    /// Prove the server writes nothing for the silence window.
    ///
    /// # Errors
    ///
    /// Returns an error if bytes arrive or the connection closes.
    pub async fn expect_silence(&mut self) -> TestResult {
        let stream = self.peer()?;
        let mut buf = [0_u8; 1];
        match timeout(SILENCE_WINDOW, stream.read(&mut buf)).await {
            Err(_) => {
                self.silence_checked = true;
                Ok(())
            }
            Ok(Ok(0)) => Err("connection closed while expecting silence".into()),
            Ok(Ok(_)) => Err("server wrote bytes while silence was expected".into()),
            Ok(Err(error)) => Err(format!("read failed while expecting silence: {error}").into()),
        }
    }

    /// Read one Hotline frame and record its header fields.
    ///
    /// # Errors
    ///
    /// Returns an error if the frame is invalid or incomplete.
    pub async fn read_hotline_frame(&mut self) -> TestResult {
        let stream = self.peer()?;
        let mut header_bytes = vec![0_u8; TRANSACTION_HEADER_LEN];
        timeout(IO_TIMEOUT, stream.read_exact(&mut header_bytes)).await??;
        let array: [u8; TRANSACTION_HEADER_LEN] = header_bytes
            .as_slice()
            .try_into()
            .map_err(|_| "header slice must have twenty bytes")?;
        let header = TransactionHeader::parse(array).map_err(|error| error.to_string())?;
        let payload_len = usize::try_from(header.data_size().value())?;
        let mut payload = vec![0_u8; payload_len];
        timeout(IO_TIMEOUT, stream.read_exact(&mut payload)).await??;
        let mut buf = BytesMut::from(header_bytes.as_slice());
        buf.extend_from_slice(&payload);
        let decoded = HotlineDecoder
            .decode(&mut buf)
            .map_err(|error| error.to_string())?;
        if !matches!(decoded, Decoded::Frame(_)) {
            return Err("complete Hotline frame was not decoded".into());
        }
        self.frames.push(HotlineFrame {
            is_reply: header.is_reply(),
            transaction_type: header.transaction_type().value(),
            transaction_id: header.transaction_id().value(),
            error_code: header.error_code().value(),
        });
        Ok(())
    }

    /// Compare the most recent reply with a fixture.
    ///
    /// # Errors
    ///
    /// Returns an error if no reply exists or the bytes differ.
    pub fn assert_last_reply_fixture(&self, relative: &str) -> TestResult {
        let expected = fixture(relative)?;
        let Some(actual) = self.replies.last() else {
            return Err("no reply was read".into());
        };
        if actual == &expected {
            return Ok(());
        }
        let difference = pretty_assertions::Comparison::new(&expected, actual);
        Err(format!("reply bytes differ:\n{difference}").into())
    }

    /// Return the most recent reply.
    ///
    /// # Errors
    ///
    /// Returns an error if no reply exists.
    pub fn last_reply(&self) -> TestResult<&[u8]> {
        self.replies
            .last()
            .map(Vec::as_slice)
            .ok_or_else(|| "no reply was read".into())
    }

    /// Return every reply read so far.
    #[must_use]
    pub fn replies(&self) -> &[Vec<u8>] { &self.replies }

    /// Return every parsed Hotline frame read so far.
    #[must_use]
    pub fn frames(&self) -> &[HotlineFrame] { &self.frames }

    /// Return the output read until the peer closed, if any.
    #[must_use]
    pub fn closed_output(&self) -> Option<&[u8]> { self.closed_output.as_deref() }

    /// Whether the silence check observed no output.
    #[must_use]
    pub const fn silence_checked(&self) -> bool { self.silence_checked }

    /// Return the handler observations recorded so far.
    ///
    /// # Errors
    ///
    /// Returns an error if the recorder lock is poisoned.
    pub fn observations(&self) -> TestResult<Vec<ModbusObservation>> {
        let guard = self
            .observer
            .observations
            .lock()
            .map_err(|_| "observation recorder poisoned")?;
        Ok(guard.clone())
    }

    /// Return the captured warning-level tracing output.
    ///
    /// # Errors
    ///
    /// Returns an error if the capture lock is poisoned.
    pub fn warnings(&self) -> TestResult<String> {
        let guard = self
            .captured
            .lock()
            .map_err(|_| "tracing capture poisoned")?;
        Ok(String::from_utf8_lossy(&guard).into_owned())
    }
}
