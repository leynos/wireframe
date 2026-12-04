//! A server stop with a drain deadline closes every connection gracefully.

use std::{net::SocketAddr, sync::Arc, time::Duration};

use bytes::Bytes;
use tokio::{
    net::{TcpSocket, TcpStream},
    sync::Notify,
    time::{Instant, timeout},
};
use wireframe::{
    app::WireframeApp,
    close::{CloseMode, CloseRequest},
};
use wireframe_testing::TestResult;

use super::support::{
    CloseFixture,
    DRAIN_DEADLINE,
    EVENT_TIMEOUT,
    expect_end_of_stream,
    expect_frame,
    only_connection,
    spawn_server,
    wait_until_registry_empty,
};

/// A server stop with a drain deadline writes frames queued before the stop.
///
/// Every idle connection has one frame queued when the stop is requested; each
/// peer reads its frame and then the end of the stream, and the server drains
/// cleanly well inside the deadline.
#[tokio::test]
async fn a_draining_stop_writes_frames_queued_to_idle_connections() -> TestResult {
    /// Number of idle connections the drain must serve.
    const PEERS: usize = 3;
    let (fixture, app) = CloseFixture::new()?;
    let (addr, shutdown) = spawn_server(app).await?;
    let mut clients = Vec::with_capacity(PEERS);
    for _ in 0..PEERS {
        clients.push(TcpStream::connect(addr).await?);
    }
    let records = fixture.protocol.wait_for_setups(PEERS).await?;
    for record in &records {
        record
            .handle
            .push_low_priority(Bytes::from_static(b"shutting down"))
            .await
            .map_err(|error| format!("the farewell should be accepted: {error:?}"))?;
    }

    shutdown.stop_with_drain(DRAIN_DEADLINE);

    for client in &mut clients {
        expect_frame(client, b"shutting down").await?;
        expect_end_of_stream(client).await?;
    }
    timeout(EVENT_TIMEOUT, shutdown.drained())
        .await
        .map_err(|_| "the drain should finish once every peer has been served")??;
    fixture.expect_teardowns(PEERS).await?;
    wait_until_registry_empty(&fixture.registry).await
}

/// Payload larger than the buffers a loopback write could drain.
const IN_FLIGHT: usize = 16 * 1024 * 1024 - 1;
/// Maximum frame length accepted by the stalled peer's connection codec.
const MAX_FRAME_LENGTH: usize = 16 * 1024 * 1024;
/// Client receive buffer, small enough to stall the write after one window.
const RECEIVE_BUFFER: u32 = 4096;

/// Connect a peer that never reads, and queue a frame it cannot absorb.
///
/// The client asks for a tiny receive buffer, so a frame far larger than the
/// socket buffers stays in flight for as long as the server keeps writing it.
/// Only a bound on the server's side can end that write.
async fn connect_stalled_peer(fixture: &CloseFixture, addr: SocketAddr) -> TestResult<TcpStream> {
    // The socket's family has to follow the listener's; see the matching note
    // in `server_push_shutdown.rs`.
    let socket = match addr {
        SocketAddr::V4(_) => TcpSocket::new_v4()?,
        SocketAddr::V6(_) => TcpSocket::new_v6()?,
    };
    socket.set_recv_buffer_size(RECEIVE_BUFFER)?;
    let client = socket.connect(addr).await?;
    let (_, handle) = only_connection(&fixture.protocol).await?;
    handle
        .push_high_priority(Bytes::from(vec![b'p'; IN_FLIGHT]))
        .await
        .map_err(|error| format!("the pending push should be accepted: {error:?}"))?;
    // Peeking consumes nothing, so the peer still never reads; a byte to peek
    // at proves the server has started the write that is about to block.
    let mut first = [0u8; 1];
    let peeked = timeout(EVENT_TIMEOUT, client.peek(&mut first))
        .await
        .map_err(|_| "the server never started writing the queued frame")??;
    if peeked == 0 {
        return Err("the server closed the connection without writing the queued frame".into());
    }
    Ok(client)
}

/// A peer that does not read cannot hold the drain past the deadline.
#[tokio::test]
async fn a_peer_that_does_not_read_cannot_hold_the_drain_past_its_deadline() -> TestResult {
    /// Deadline the drain is given.
    const DEADLINE: Duration = Duration::from_millis(300);
    /// Slack allowed for the server to observe the deadline and finish.
    const SLACK: Duration = Duration::from_secs(3);

    let (fixture, app) = CloseFixture::with_max_frame_length(MAX_FRAME_LENGTH)?;
    let (addr, shutdown) = spawn_server(app).await?;
    let client = connect_stalled_peer(&fixture, addr).await?;

    let started = Instant::now();
    shutdown.stop_with_drain(DEADLINE);
    timeout(DEADLINE + SLACK, shutdown.drained())
        .await
        .map_err(|_| "a peer that does not read held the drain past its deadline")??;

    if started.elapsed() < DEADLINE {
        return Err("a blocked write should keep the whole drain deadline".into());
    }
    fixture.expect_teardowns(1).await?;
    wait_until_registry_empty(&fixture.registry).await?;
    drop(client);
    Ok(())
}

/// A plain stop during a drain abandons a blocked write at once.
///
/// The peer never reads, so the drain alone would hold its write until the
/// deadline, which is far longer than this test waits. Only the stop's own
/// rule — a write that would block is abandoned — can end the drain in time.
#[tokio::test]
async fn a_stop_during_a_drain_abandons_a_blocked_write_at_once() -> TestResult {
    let (fixture, app) = CloseFixture::with_max_frame_length(MAX_FRAME_LENGTH)?;
    let (addr, shutdown) = spawn_server(app).await?;
    let client = connect_stalled_peer(&fixture, addr).await?;
    let (_, handle) = only_connection(&fixture.protocol).await?;

    shutdown.stop_with_drain(DRAIN_DEADLINE);
    shutdown.stop();
    timeout(EVENT_TIMEOUT, shutdown.drained())
        .await
        .map_err(|_| "a stop should end a drain whose write is blocked")??;

    if handle.request_close(CloseMode::Immediate) != Ok(CloseRequest::AlreadyClosed) {
        return Err("the connection should have ended with the server".into());
    }
    drop(client);
    Ok(())
}

/// A setup callback that never finishes cannot hold the drain either.
///
/// Setup produced no state, so the connection is dropped at the deadline
/// without a teardown.
#[tokio::test]
async fn a_pending_setup_cannot_hold_the_drain_past_its_deadline() -> TestResult {
    /// Deadline the drain is given.
    const DEADLINE: Duration = Duration::from_millis(300);
    /// Slack allowed for the server to observe the deadline and finish.
    const SLACK: Duration = Duration::from_secs(3);

    let entered = Arc::new(Notify::new());
    let default_app: WireframeApp = WireframeApp::default();
    let app = default_app.on_connection_setup({
        let setup_entered = Arc::clone(&entered);
        move || {
            setup_entered.notify_one();
            std::future::pending::<()>()
        }
    })?;
    let (addr, shutdown) = spawn_server(app).await?;
    let client = TcpStream::connect(addr).await?;
    timeout(EVENT_TIMEOUT, entered.notified())
        .await
        .map_err(|_| "connection setup never started")?;

    let started = Instant::now();
    shutdown.stop_with_drain(DEADLINE);
    timeout(DEADLINE + SLACK, shutdown.drained())
        .await
        .map_err(|_| "a pending setup held the drain past its deadline")??;

    if started.elapsed() < DEADLINE {
        return Err("a pending setup should keep the whole drain deadline".into());
    }
    drop(client);
    Ok(())
}
