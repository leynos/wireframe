//! A peer that stops reading while the server still has frames to write.
//!
//! A frame far larger than the socket buffers stays in flight for as long as
//! the server keeps writing it, so only a server-side bound can end the write.
//! Tests that need that state build it here rather than in the shared close
//! harness, which the behavioural fixture also includes and which would
//! otherwise carry these helpers as dead code.

use std::net::SocketAddr;

use bytes::Bytes;
use tokio::{
    net::{TcpSocket, TcpStream},
    time::timeout,
};
use wireframe_testing::TestResult;

use crate::support::{CloseFixture, EVENT_TIMEOUT, only_connection};

/// Payload larger than the buffers a loopback write could drain.
pub const IN_FLIGHT: usize = 16 * 1024 * 1024 - 1;
/// Maximum frame length accepted by the stalled peer's connection codec.
pub const MAX_FRAME_LENGTH: usize = 16 * 1024 * 1024;
/// Client receive buffer, small enough to stall the write after one window.
const RECEIVE_BUFFER: u32 = 4096;

/// Connect a peer that never reads, and queue a frame it cannot absorb.
///
/// The client asks for a tiny receive buffer, so a frame far larger than the
/// socket buffers stays in flight for as long as the server keeps writing it.
/// Only a bound on the server's side can end that write.
pub async fn connect_stalled_peer(
    fixture: &CloseFixture,
    addr: SocketAddr,
) -> TestResult<TcpStream> {
    let client = connect_stalled_client(addr).await?;
    queue_unreadable_push(fixture, &client).await?;
    Ok(client)
}

/// Connect a peer that asks for a tiny receive buffer and never reads.
pub async fn connect_stalled_client(addr: SocketAddr) -> TestResult<TcpStream> {
    // The socket's family has to follow the listener's; see the matching note
    // in `server_push_shutdown.rs`.
    let socket = match addr {
        SocketAddr::V4(_) => TcpSocket::new_v4()?,
        SocketAddr::V6(_) => TcpSocket::new_v6()?,
    };
    socket.set_recv_buffer_size(RECEIVE_BUFFER)?;
    Ok(socket.connect(addr).await?)
}

/// Queue a frame the stalled peer cannot absorb, and prove the write started.
///
/// Peeking consumes nothing, so the peer still never reads; a byte to peek at
/// proves the server has started the write that is about to block.
pub async fn queue_unreadable_push(fixture: &CloseFixture, client: &TcpStream) -> TestResult<()> {
    let (_, handle) = only_connection(&fixture.protocol).await?;
    handle
        .push_high_priority(Bytes::from(vec![b'p'; IN_FLIGHT]))
        .await
        .map_err(|error| format!("the pending push should be accepted: {error:?}"))?;
    let mut first = [0u8; 1];
    let peeked = timeout(EVENT_TIMEOUT, client.peek(&mut first))
        .await
        .map_err(|_| "the server never started writing the queued frame")??;
    if peeked == 0 {
        return Err("the server closed the connection without writing the queued frame".into());
    }
    Ok(())
}
