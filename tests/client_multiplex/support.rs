//! Shared fixtures for the multiplexed client acceptance tests.
//!
//! The fixture owns one session, its in-memory peer, and the driver task, and
//! supplies the two fallible assertions the tests use in place of panicking
//! macros.

use std::{future::Future, io, sync::Arc, time::Duration};

use bytes::{Buf, Bytes, BytesMut};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex},
    sync::Notify,
    task::JoinHandle,
    time::timeout,
};
use tokio_util::codec::Encoder;
use wireframe::{
    byte_order::write_network_u32,
    client::{ClientError, FrameCorrelation, MultiplexConfig, MultiplexHandle, multiplex},
    codec::{
        FrameCodec,
        examples::{FixedHeaderFrame, FixedHeaderFrameCodec},
    },
    test_helpers::{JoinOutcome, ServerTaskGuard},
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

/// Spawn a scripted peer under an owning guard.
pub(super) fn spawn_peer<F>(future: F) -> ServerTaskGuard<io::Result<()>>
where
    F: Future<Output = io::Result<()>> + Send + 'static,
{
    ServerTaskGuard::new(tokio::spawn(future))
}

/// Report a scripted peer's join outcome without discarding its I/O error.
fn check_peer_outcome(outcome: JoinOutcome<io::Result<()>>) -> TestResult {
    match outcome {
        JoinOutcome::Finished(result) => {
            result.map_err(|error| format!("scripted peer failed: {error}").into())
        }
        JoinOutcome::Failed(error) => Err(format!("scripted peer task failed: {error}").into()),
        JoinOutcome::TimedOut => Err("scripted peer did not finish within the call timeout".into()),
    }
}

/// Run a peer scenario to completion, bounding and preserving the peer join.
///
/// A body error or panic aborts and awaits the peer before propagating. On
/// success the peer is joined within [`CALL_TIMEOUT`], with an expired join
/// aborted and awaited by [`ServerTaskGuard`] before the timeout is reported.
pub(super) async fn run_with_peer<R, Fut>(
    peer: ServerTaskGuard<io::Result<()>>,
    body: Fut,
) -> TestResult<R>
where
    Fut: Future<Output = TestResult<R>>,
{
    let (value, outcome) = peer.run_and_join_within(CALL_TIMEOUT, body).await?;
    check_peer_outcome(outcome)?;
    Ok(value)
}

/// Notifiers that let a scripted peer rendezvous with its scenario.
#[derive(Clone)]
pub(super) struct PeerSignals {
    /// Raised by the peer once it has read both requests.
    pub(super) both_received: Arc<Notify>,
    /// Raised by the test when the peer may answer.
    pub(super) release: Arc<Notify>,
    /// Raised by the test when the peer may write its late reply.
    pub(super) late_reply: Arc<Notify>,
    /// Raised by the test when the peer may stop and close its stream.
    pub(super) peer_release: Arc<Notify>,
}

impl PeerSignals {
    /// Build an unsignalled set of notifiers.
    pub(super) fn new() -> Self {
        Self {
            both_received: Arc::new(Notify::new()),
            release: Arc::new(Notify::new()),
            late_reply: Arc::new(Notify::new()),
            peer_release: Arc::new(Notify::new()),
        }
    }
}

/// Read both requests, then answer the second before the first.
pub(super) async fn reverse_order_peer(
    mut peer: DuplexStream,
    signals: PeerSignals,
) -> io::Result<()> {
    // Record the order the requests arrive in, so the replies are guaranteed
    // to leave in the opposite order whatever the scheduler does.
    let first_key = frame_key(&read_frame(&mut peer).await?)?;
    let second_key = frame_key(&read_frame(&mut peer).await?)?;
    signals.both_received.notify_one();
    signals.release.notified().await;
    write_reply(&mut peer, second_key, &write_network_u32(second_key)).await?;
    write_reply(&mut peer, first_key, &write_network_u32(first_key)).await
}

/// Read both requests, answer the survivor, then answer the abandoned key.
pub(super) async fn dropped_waiter_peer(
    mut peer: DuplexStream,
    signals: PeerSignals,
) -> io::Result<()> {
    let _first = read_frame(&mut peer).await?;
    let _second = read_frame(&mut peer).await?;
    signals.both_received.notify_one();
    signals.release.notified().await;
    write_reply(&mut peer, 11, b"survivor").await?;
    signals.late_reply.notified().await;
    write_reply(&mut peer, 10, b"abandoned").await?;
    signals.peer_release.notified().await;
    Ok(())
}

/// Start a session and a scripted peer task guarded from spawn.
pub(super) fn start_with_peer<Fut, MakePeer>(
    max_pending: usize,
    make_peer: MakePeer,
) -> TestResult<(Session, PeerSignals, ServerTaskGuard<io::Result<()>>)>
where
    MakePeer: FnOnce(DuplexStream, PeerSignals) -> Fut,
    Fut: Future<Output = io::Result<()>> + Send + 'static,
{
    let mut session = Session::new(max_pending);
    let peer = session.take_peer()?;
    let signals = PeerSignals::new();
    let peer_task = spawn_peer(make_peer(peer, signals.clone()));
    Ok((session, signals, peer_task))
}

/// Run a scripted peer scenario and shut the session down on success.
///
/// The peer task is owned from spawn and joined within [`CALL_TIMEOUT`]. A
/// body error or panic aborts and awaits the peer before propagating, and the
/// peer's own I/O error is reported rather than discarded.
pub(super) async fn run_peer_scenario<R, Fut, MakePeer, Body>(
    max_pending: usize,
    make_peer: MakePeer,
    body: Body,
) -> TestResult<R>
where
    MakePeer: FnOnce(DuplexStream, PeerSignals) -> Fut,
    Fut: Future<Output = io::Result<()>> + Send + 'static,
    Body: AsyncFnOnce(&Session, &PeerSignals) -> TestResult<R>,
{
    let (mut session, signals, peer_task) = start_with_peer(max_pending, make_peer)?;
    let value = run_with_peer(peer_task, async { body(&session, &signals).await }).await?;
    session.shutdown().await?;
    Ok(value)
}

/// Wait until the session releases every retained key.
///
/// # Errors
///
/// Returns an error when the drain does not finish within [`CALL_TIMEOUT`].
pub(super) async fn wait_for_drain(handle: &Handle) -> TestResult {
    timeout(CALL_TIMEOUT, async {
        while handle.pending_count() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    Ok(())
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
