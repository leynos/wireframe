//! Real termination paths emit their bounded reason labels.
//!
//! The recorder is thread-local, so the test uses a current-thread runtime
//! and one test function to keep every driver task on the recording thread.
#![cfg(all(feature = "metrics", not(loom)))]
#![forbid(unsafe_code)]

use std::{
    error::Error,
    io,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use bytes::Bytes;
use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf, duplex},
    time::timeout,
};
use wireframe::{
    client::{FrameCorrelation, MultiplexConfig, multiplex},
    codec::examples::{HotlineFrame, HotlineFrameCodec},
    metrics::MULTIPLEX_SESSION_TERMINATIONS,
};

#[path = "common/fallible_assertions/check.rs"]
mod fallible_check;
#[path = "common/fallible_assertions/check_eq.rs"]
mod fallible_check_eq;

use fallible_check::check;
use fallible_check_eq::check_eq;

/// Bound every wait so a wedged termination fails instead of hanging.
const WAIT: Duration = Duration::from_secs(5);

/// Test-local adapter over the Hotline header's transaction identifier.
#[derive(Clone)]
struct HotlineIds;

impl FrameCorrelation for HotlineIds {
    type Frame = HotlineFrame;
    type Key = u32;

    fn stamp_key(&self, frame: &mut HotlineFrame, key: &u32) { frame.transaction_id = *key; }

    fn reply_key(&self, frame: &HotlineFrame) -> Option<u32> { Some(frame.transaction_id) }
}

/// A transport that reads nothing and fails every write.
struct FailingWriter;

impl AsyncRead for FailingWriter {
    fn poll_read(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Poll::Pending
    }
}

impl AsyncWrite for FailingWriter {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        Poll::Ready(Err(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "write failed",
        )))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// Count the termination counter for `reason`, draining the snapshot.
fn termination_count(snapshotter: &Snapshotter, reason: &str) -> u64 {
    snapshotter
        .snapshot()
        .into_vec()
        .into_iter()
        .find_map(|(key, _, _, value)| {
            if key.key().name() != MULTIPLEX_SESSION_TERMINATIONS {
                return None;
            }
            let matches = key
                .key()
                .labels()
                .any(|label| label.key() == "reason" && label.value() == reason);
            if !matches {
                return None;
            }
            match value {
                DebugValue::Counter(count) => Some(count),
                _ => None,
            }
        })
        .unwrap_or(0)
}

#[test]
fn termination_paths_emit_their_reason() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    metrics::with_local_recorder(&recorder, || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build runtime");
        runtime.block_on(async {
            closed_path(&snapshotter).await.expect("closed path");
            eof_path(&snapshotter).await.expect("peer eof path");
            handles_path(&snapshotter).await.expect("handles path");
            read_failure_path(&snapshotter).await.expect("read failure");
            write_failure_path(&snapshotter)
                .await
                .expect("write failure");
            dropped_path(&snapshotter).expect("driver drop path");
        });
    });
}

/// An explicit close records `closed`.
async fn closed_path(snapshotter: &Snapshotter) -> Result<(), Box<dyn Error>> {
    let (client, _peer) = duplex(4096);
    let (handle, driver) = session(client);
    let task = tokio::spawn(driver.run());
    handle.close();
    let outcome = timeout(WAIT, task).await??;
    outcome?;
    check_eq(termination_count(snapshotter, "closed"), 1, "closed")?;
    Ok(())
}

/// Peer EOF records `peer_eof`.
async fn eof_path(snapshotter: &Snapshotter) -> Result<(), Box<dyn Error>> {
    let (client, peer) = duplex(4096);
    let (_handle, driver) = session(client);
    let task = tokio::spawn(driver.run());
    drop(peer);
    let outcome = timeout(WAIT, task).await??;
    outcome?;
    check_eq(termination_count(snapshotter, "peer_eof"), 1, "peer_eof")?;
    Ok(())
}

/// Losing every handle records `handles_dropped`.
async fn handles_path(snapshotter: &Snapshotter) -> Result<(), Box<dyn Error>> {
    let (client, _peer) = duplex(4096);
    let (handle, driver) = session(client);
    let task = tokio::spawn(driver.run());
    drop(handle);
    let outcome = timeout(WAIT, task).await??;
    outcome?;
    check_eq(
        termination_count(snapshotter, "handles_dropped"),
        1,
        "handles_dropped",
    )?;
    Ok(())
}

/// A malformed inbound frame records `read_error`.
async fn read_failure_path(snapshotter: &Snapshotter) -> Result<(), Box<dyn Error>> {
    let (client, mut peer) = duplex(4096);
    let (_handle, driver) = session(client);
    let task = tokio::spawn(driver.run());
    peer.write_all(&malformed_frame()).await?;
    let outcome = timeout(WAIT, task).await??;
    check(outcome.is_err(), "a decode failure must fail run")?;
    check_eq(
        termination_count(snapshotter, "read_error"),
        1,
        "read_error",
    )?;
    Ok(())
}

/// A failed write records `write_error`.
async fn write_failure_path(snapshotter: &Snapshotter) -> Result<(), Box<dyn Error>> {
    let (handle, driver) = multiplex(
        FailingWriter,
        HotlineFrameCodec::new(1024),
        HotlineIds,
        MultiplexConfig::default(),
    );
    let task = tokio::spawn(driver.run());
    let _call = timeout(WAIT, handle.call_payload(1, Bytes::from_static(b"x"))).await?;
    let outcome = timeout(WAIT, task).await??;
    check(outcome.is_err(), "a write failure must fail run")?;
    check_eq(
        termination_count(snapshotter, "write_error"),
        1,
        "write_error",
    )?;
    Ok(())
}

/// Dropping an unpolled driver records `driver_dropped`.
fn dropped_path(snapshotter: &Snapshotter) -> Result<(), Box<dyn Error>> {
    let (client, _peer) = duplex(4096);
    let (_handle, driver) = session(client);
    drop(driver);
    check_eq(
        termination_count(snapshotter, "driver_dropped"),
        1,
        "driver_dropped",
    )?;
    Ok(())
}

/// Build a session with the Hotline adapter.
fn session(
    client: tokio::io::DuplexStream,
) -> (
    wireframe::client::MultiplexHandle<HotlineFrameCodec, HotlineIds>,
    wireframe::client::MultiplexDriver<tokio::io::DuplexStream, HotlineFrameCodec, HotlineIds>,
) {
    multiplex(
        client,
        HotlineFrameCodec::new(1024),
        HotlineIds,
        MultiplexConfig::default(),
    )
}

/// Build a frame whose declared lengths disagree.
fn malformed_frame() -> Vec<u8> {
    let mut frame = Vec::new();
    frame.extend_from_slice(&wireframe::byte_order::write_network_u32(4));
    frame.extend_from_slice(&wireframe::byte_order::write_network_u32(99));
    frame.extend_from_slice(&wireframe::byte_order::write_network_u32(0));
    frame.extend_from_slice(&[0_u8; 8]);
    frame
}
