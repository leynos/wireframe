//! Transport helpers shared by the codec-driver boundary suites.
//!
//! The suites compare socket bytes against layouts built by hand, never by
//! calling the codec under test. The default layout is a four-byte big-endian
//! length followed by the payload; the fixed-header layout is the 20-byte
//! header documented on `FixedHeaderFrameCodec`. Include this module with
//! `#[path = "common/boundary_harness.rs"] mod boundary_harness;` from each
//! consumer, and use every item so denied warnings stay clean.

use std::{net::SocketAddr, time::Duration};

use tokio::{
    io::{AsyncRead, AsyncReadExt},
    sync::oneshot,
    time::timeout,
};
use wireframe::{
    app::{Envelope, Packet, WireframeApp},
    codec::FrameCodec,
    frame::FrameMetadata,
    message::{DecodeWith, EncodeWith},
    serializer::{BincodeSerializer, MessageCompatibilitySerializer, Serializer},
    server::{ServerShutdown, WireframeServer},
};
use wireframe_testing::{TestResult, unused_listener, wait_for_server_readiness};

/// Upper bound for each bounded transport read or server stop.
pub const EVENT_TIMEOUT: Duration = Duration::from_secs(5);
/// Bytes in a fixed-header frame header.
pub const FIXED_HEADER_LEN: usize = 20;
/// Bytes in the default codec's big-endian length prefix.
const LENGTH_PREFIX_LEN: usize = 4;
/// Reserved zero bytes at the end of a fixed header.
const FIXED_HEADER_RESERVED_LEN: usize = 8;

/// Parsed fields of a fixed-header frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FixedHeaderWire {
    /// Declared payload length.
    pub payload_len: u32,
    /// Declared length of the header and payload together.
    pub frame_len: u32,
    /// Transaction identifier from the header.
    pub transaction_id: u32,
    /// Reserved header bytes, written zero.
    pub reserved: u64,
}

/// One complete frame read from a raw peer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReadFrame {
    /// Exact bytes read from the wire, header included.
    pub wire: Vec<u8>,
    /// Payload bytes after the transport header.
    pub payload: Vec<u8>,
    /// Fixed-header fields when the frame uses the fixed-header layout.
    pub fixed: Option<FixedHeaderWire>,
}

/// Start a one-worker server for `app` and wait until it accepts connections.
///
/// Generic over the application's serializer and codec, matching the server's
/// own `FactoryResult` bounds.
///
/// # Errors
///
/// Returns the listener, bind, readiness, or drain error.
pub async fn spawn_server<Ser, Ctx, E, Codec>(
    app: WireframeApp<Ser, Ctx, E, Codec>,
) -> TestResult<(SocketAddr, ServerShutdown)>
where
    Ser: Serializer
        + FrameMetadata<Frame = Envelope>
        + MessageCompatibilitySerializer
        + Send
        + Sync
        + 'static,
    Ctx: Send + 'static,
    E: Packet,
    Codec: FrameCodec,
    Envelope: DecodeWith<Ser> + EncodeWith<Ser>,
{
    let listener = unused_listener()?;
    let server = WireframeServer::from_app(app)
        .workers(1)
        .bind_existing_listener(listener)?;
    let addr = server.local_addr().ok_or("server local address missing")?;
    let (ready_tx, ready_rx) = oneshot::channel();
    let shutdown = server.ready_signal(ready_tx).spawn().await?;
    wait_for_server_readiness(ready_rx).await?;
    Ok((addr, shutdown))
}

/// Stop the server and wait for its accept loops to drain.
///
/// # Errors
///
/// Returns a timeout or drain error if the server does not finish.
pub async fn stop(shutdown: &ServerShutdown) -> TestResult<()> {
    shutdown.stop();
    timeout(EVENT_TIMEOUT, shutdown.drained())
        .await
        .map_err(|_| "the server did not finish draining after a stop request")??;
    Ok(())
}

/// Read exactly `len` bytes, or `None` on a clean end of file.
///
/// A close after some bytes have been read is an error, so a truncated frame
/// cannot masquerade as a clean boundary. Every wait is bounded by
/// [`EVENT_TIMEOUT`].
///
/// # Errors
///
/// Returns an error on timeout, I/O failure, or a partial read before close.
pub async fn read_n_or_eof<R>(stream: &mut R, len: usize) -> TestResult<Option<Vec<u8>>>
where
    R: AsyncRead + Unpin,
{
    let mut bytes = Vec::with_capacity(len);
    let mut buf = [0_u8; 4096];
    while bytes.len() < len {
        let want = (len - bytes.len()).min(buf.len());
        let dest = buf
            .get_mut(..want)
            .ok_or("the read buffer must cover the requested slice")?;
        let read = timeout(EVENT_TIMEOUT, stream.read(dest))
            .await
            .map_err(|_| format!("timed out reading {} of {len} bytes", bytes.len()))??;
        if read == 0 {
            if bytes.is_empty() {
                return Ok(None);
            }
            return Err(format!("peer closed after {} of {len} bytes", bytes.len()).into());
        }
        let filled = buf
            .get(..read)
            .ok_or("the read length must fit the read buffer")?;
        bytes.extend_from_slice(filled);
    }
    Ok(Some(bytes))
}

/// Read one default-codec frame, or `None` when the peer closes cleanly.
///
/// # Errors
///
/// Returns a framing, timeout, or I/O error.
#[expect(
    clippy::big_endian_bytes,
    reason = "the default frame length prefix is defined in network byte order"
)]
pub async fn read_default_frame_or_eof<R>(stream: &mut R) -> TestResult<Option<ReadFrame>>
where
    R: AsyncRead + Unpin,
{
    let Some(prefix) = read_n_or_eof(stream, LENGTH_PREFIX_LEN).await? else {
        return Ok(None);
    };
    let len_bytes: [u8; LENGTH_PREFIX_LEN] = prefix
        .as_slice()
        .try_into()
        .map_err(|_| "a length prefix must be four bytes")?;
    let payload_len = usize::try_from(u32::from_be_bytes(len_bytes))?;
    let payload = read_n_or_eof(stream, payload_len)
        .await?
        .ok_or("peer closed inside a frame payload")?;
    let mut wire = prefix;
    wire.extend_from_slice(&payload);
    Ok(Some(ReadFrame {
        wire,
        payload,
        fixed: None,
    }))
}

/// Read one fixed-header frame, or `None` when the peer closes cleanly.
///
/// # Errors
///
/// Returns a framing, timeout, or I/O error.
pub async fn read_fixed_frame_or_eof<R>(stream: &mut R) -> TestResult<Option<ReadFrame>>
where
    R: AsyncRead + Unpin,
{
    let Some(header_bytes) = read_n_or_eof(stream, FIXED_HEADER_LEN).await? else {
        return Ok(None);
    };
    let header = parse_fixed_header(&header_bytes)?;
    let payload = if header.payload_len == 0 {
        Vec::new()
    } else {
        let payload_len = usize::try_from(header.payload_len)?;
        read_n_or_eof(stream, payload_len)
            .await?
            .ok_or("peer closed inside a fixed-header payload")?
    };
    let mut wire = header_bytes;
    wire.extend_from_slice(&payload);
    Ok(Some(ReadFrame {
        wire,
        payload,
        fixed: Some(header),
    }))
}

/// Parse the 20-byte fixed header from `bytes`.
///
/// # Errors
///
/// Returns an error when `bytes` is shorter than the header.
#[expect(
    clippy::big_endian_bytes,
    reason = "fixed-header fields are defined in network byte order"
)]
pub fn parse_fixed_header(bytes: &[u8]) -> TestResult<FixedHeaderWire> {
    let header = bytes
        .get(..FIXED_HEADER_LEN)
        .ok_or("a fixed header must be 20 bytes")?;
    let word = |offset: usize| -> TestResult<u32> {
        let field: [u8; 4] = header
            .get(offset..offset + 4)
            .ok_or("a fixed header field must be four bytes")?
            .try_into()
            .map_err(|_| "a fixed header field must be four bytes")?;
        Ok(u32::from_be_bytes(field))
    };
    let reserved: [u8; FIXED_HEADER_RESERVED_LEN] = header
        .get(12..FIXED_HEADER_LEN)
        .ok_or("the fixed header reserved field must be eight bytes")?
        .try_into()
        .map_err(|_| "the fixed header reserved field must be eight bytes")?;
    Ok(FixedHeaderWire {
        payload_len: word(0)?,
        frame_len: word(4)?,
        transaction_id: word(8)?,
        reserved: u64::from_be_bytes(reserved),
    })
}

/// Encode `payload` in the default four-byte big-endian length layout.
///
/// # Errors
///
/// Returns an error when the payload length does not fit the `u32` prefix.
#[expect(
    clippy::big_endian_bytes,
    reason = "the default frame length prefix is defined in network byte order"
)]
pub fn encode_default_frame(payload: &[u8]) -> TestResult<Vec<u8>> {
    let len = u32::try_from(payload.len()).map_err(|_| "payload length exceeds u32")?;
    let mut wire = Vec::with_capacity(LENGTH_PREFIX_LEN + payload.len());
    wire.extend_from_slice(&len.to_be_bytes());
    wire.extend_from_slice(payload);
    Ok(wire)
}

/// Encode just the fixed header for a declared payload length.
///
/// # Errors
///
/// Returns an error when the frame length overflows `u32`.
#[expect(
    clippy::big_endian_bytes,
    reason = "fixed-header fields are defined in network byte order"
)]
pub fn encode_fixed_header_prefix(payload_len: u32, transaction_id: u32) -> TestResult<Vec<u8>> {
    let frame_len = payload_len
        .checked_add(u32::try_from(FIXED_HEADER_LEN).map_err(|_| "header length exceeds u32")?)
        .ok_or("frame length overflows u32")?;
    let mut wire = Vec::with_capacity(FIXED_HEADER_LEN);
    wire.extend_from_slice(&payload_len.to_be_bytes());
    wire.extend_from_slice(&frame_len.to_be_bytes());
    wire.extend_from_slice(&transaction_id.to_be_bytes());
    wire.extend_from_slice(&[0_u8; FIXED_HEADER_RESERVED_LEN]);
    Ok(wire)
}

/// Encode the fixed header followed by `payload`.
///
/// # Errors
///
/// Returns an error when the length fields cannot represent the payload.
pub fn encode_fixed_header_frame(payload: &[u8], transaction_id: u32) -> TestResult<Vec<u8>> {
    let payload_len = u32::try_from(payload.len()).map_err(|_| "payload length exceeds u32")?;
    let mut wire = encode_fixed_header_prefix(payload_len, transaction_id)?;
    wire.extend_from_slice(payload);
    Ok(wire)
}

/// Serialize one envelope with the production serializer, without framing it.
///
/// # Errors
///
/// Returns the serializer's failure.
pub fn serialize_envelope(
    id: u32,
    correlation_id: Option<u64>,
    payload: &[u8],
) -> TestResult<Vec<u8>> {
    Ok(BincodeSerializer.serialize(&Envelope::new(id, correlation_id, payload.to_vec()))?)
}
