//! Shared fixtures for the multiplexed client acceptance tests.
//!
//! The fixture owns one session, its in-memory peer, and the driver task, and
//! supplies the two fallible assertions the tests use in place of panicking
//! macros.

use std::{io, time::Duration};

use bytes::{Buf, Bytes, BytesMut};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex},
    task::JoinHandle,
    time::timeout,
};
use tokio_util::codec::Encoder;
use wireframe::{
    client::{ClientError, FrameCorrelation, MultiplexConfig, MultiplexHandle, multiplex},
    codec::{
        FrameCodec,
        examples::{FixedHeaderFrame, FixedHeaderFrameCodec},
    },
};
use wireframe_testing::TestResult;

#[path = "../common/fallible_assertions/check.rs"]
mod fallible_check;
#[path = "../common/fallible_assertions/check_eq.rs"]
mod fallible_check_eq;

/// Return an error containing `message` when a predicate is false.
///
/// # Errors
///
/// Returns `Err` with the supplied message when `condition` is false.
pub(super) fn check(condition: bool, message: impl Into<String>) -> Result<(), String> {
    fallible_check::check(condition, message)
}

/// Compare two copyable values and report their context on a mismatch.
///
/// # Errors
///
/// Returns `Err` naming `message` and both values when they differ.
pub(super) fn check_eq<T>(actual: T, expected: T, message: &str) -> Result<(), String>
where
    T: std::fmt::Debug + PartialEq + Copy,
{
    fallible_check_eq::check_eq(actual, expected, message)
}

/// Bound every wait so a routing bug fails instead of hanging the suite.
pub(super) const CALL_TIMEOUT: Duration = Duration::from_secs(5);
/// Bytes in a fixed-header frame header.
pub(super) const HEADER_LEN: usize = 20;

/// Test-local adapter over the fixed-header frame's transaction identifier.
#[derive(Clone)]
pub(super) struct FixedHeaderIds;

impl FrameCorrelation for FixedHeaderIds {
    type Frame = FixedHeaderFrame;
    type Key = u32;

    fn stamp_key(&self, frame: &mut FixedHeaderFrame, key: &u32) { frame.transaction_id = *key; }

    fn reply_key(&self, frame: &FixedHeaderFrame) -> Option<u32> { Some(frame.transaction_id) }
}

/// Cloneable client handle under test.
pub(super) type Handle = MultiplexHandle<FixedHeaderFrameCodec, FixedHeaderIds>;

/// Fields the tests read from a fixed-header frame header.
pub(super) struct WireHeader {
    /// Declared payload length.
    pub(super) payload_len: usize,
    /// Declared header and payload length together.
    pub(super) frame_len: usize,
    /// Header transaction identifier.
    pub(super) transaction_id: u32,
    /// Reserved header bytes, which must stay zero.
    pub(super) reserved: u64,
}

/// Parse the fixed-header frame header, borrowing only the bytes it needs.
pub(super) fn parse_header(frame: &[u8]) -> Result<WireHeader, String> {
    if frame.len() < HEADER_LEN {
        return Err(format!("short frame: {} bytes", frame.len()));
    }
    let mut cursor = frame;
    let payload_len = usize::try_from(cursor.get_u32()).map_err(|_| "payload length")?;
    let frame_len = usize::try_from(cursor.get_u32()).map_err(|_| "frame length")?;
    Ok(WireHeader {
        payload_len,
        frame_len,
        transaction_id: cursor.get_u32(),
        reserved: cursor.get_u64(),
    })
}

/// Return the transaction identifier from a complete fixed-header frame.
pub(super) fn frame_key(frame: &[u8]) -> io::Result<u32> {
    parse_header(frame)
        .map(|header| header.transaction_id)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

/// One running session and its in-memory peer.
pub(super) struct Session {
    /// Cloneable client handle.
    pub(super) handle: Handle,
    /// Peer side of the duplex stream.
    peer: Option<DuplexStream>,
    /// Driver task, reaped on shutdown or aborted when a test fails.
    driver: Option<JoinHandle<Result<(), ClientError>>>,
}

impl Session {
    /// Start a session with the given pending bound.
    pub(super) fn new(max_pending: usize) -> Self {
        let (client, peer) = duplex(4096);
        let (handle, driver) = multiplex(
            client,
            FixedHeaderFrameCodec::new(1024),
            FixedHeaderIds,
            MultiplexConfig::default().max_pending(max_pending),
        );
        Self {
            handle,
            peer: Some(peer),
            driver: Some(tokio::spawn(driver.run())),
        }
    }

    /// Take the peer stream; a second call reports that it is gone.
    pub(super) fn take_peer(&mut self) -> Result<DuplexStream, String> {
        self.peer
            .take()
            .ok_or_else(|| "peer stream already taken".to_owned())
    }

    /// Take the driver task so a test can abort it.
    pub(super) fn take_driver(&mut self) -> Result<JoinHandle<Result<(), ClientError>>, String> {
        self.driver
            .take()
            .ok_or_else(|| "driver task already taken".to_owned())
    }

    /// Request closure, then await the driver.
    pub(super) async fn shutdown(&mut self) -> TestResult {
        self.handle.close();
        self.await_driver().await
    }

    /// Await the driver task and require an orderly end.
    pub(super) async fn await_driver(&mut self) -> TestResult {
        let Some(driver) = self.driver.as_mut() else {
            return Ok(());
        };
        let outcome = timeout(CALL_TIMEOUT, driver).await??;
        // Remove only a completed handle, so `Drop` can still abort the task
        // when this wait times out or is cancelled.
        self.driver = None;
        outcome?;
        Ok(())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(driver) = self.driver.take() {
            driver.abort();
        }
    }
}

/// Read one complete fixed-header frame from the peer side.
pub(super) async fn read_frame(peer: &mut DuplexStream) -> io::Result<Vec<u8>> {
    let mut header = [0_u8; HEADER_LEN];
    peer.read_exact(&mut header).await?;
    let mut cursor = header.as_slice();
    let payload_len = usize::try_from(cursor.get_u32())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "payload length"))?;
    let frame_len = usize::try_from(cursor.get_u32())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "frame length"))?;
    if frame_len != HEADER_LEN + payload_len {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "inconsistent frame lengths",
        ));
    }
    let mut frame = header.to_vec();
    frame.resize(frame_len, 0);
    let tail = frame
        .get_mut(HEADER_LEN..)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "short frame"))?;
    peer.read_exact(tail).await?;
    Ok(frame)
}

/// Write one fixed-header reply frame with the codec's own encoder.
pub(super) async fn write_reply(
    peer: &mut DuplexStream,
    transaction_id: u32,
    payload: &[u8],
) -> io::Result<()> {
    let codec = FixedHeaderFrameCodec::new(1024);
    let mut encoder = codec.encoder();
    let mut buffer = BytesMut::new();
    encoder.encode(
        FixedHeaderFrame {
            transaction_id,
            payload: Bytes::copy_from_slice(payload),
        },
        &mut buffer,
    )?;
    peer.write_all(&buffer).await
}

/// Require a session-closed error with the expected publication state.
pub(super) fn check_session_closed(
    error: &ClientError,
    expected_published: bool,
) -> Result<(), String> {
    match error {
        ClientError::SessionClosed { published } => check_eq(
            *published,
            expected_published,
            "session close publication state",
        ),
        other => Err(format!("expected SessionClosed, got {other:?}")),
    }
}
