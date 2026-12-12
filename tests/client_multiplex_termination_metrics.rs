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
    codec::examples::{FixedHeaderFrame, FixedHeaderFrameCodec},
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

/// Test-local adapter over the fixed-header frame's transaction identifier.
#[derive(Clone)]
struct FixedHeaderIds;

impl FrameCorrelation for FixedHeaderIds {
    type Frame = FixedHeaderFrame;
    type Key = u32;

    fn stamp_key(&self, frame: &mut FixedHeaderFrame, key: &u32) { frame.transaction_id = *key; }

    fn reply_key(&self, frame: &FixedHeaderFrame) -> Option<u32> { Some(frame.transaction_id) }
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

    /// Succeed, so the drive error stays the only failure to report.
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
            for ending in [
                Ending::Closed,
                Ending::PeerEof,
                Ending::HandlesDropped,
                Ending::ReadError,
            ] {
                ending_path(&snapshotter, ending)
                    .await
                    .expect("termination path");
            }
            write_failure_path(&snapshotter)
                .await
                .expect("write failure");
            dropped_path(&snapshotter).expect("driver drop path");
        });
    });
}

/// How a session ends in the termination scenarios.
#[derive(Clone, Copy)]
enum Ending {
    /// An explicit close.
    Closed,
    /// The peer closes its stream.
    PeerEof,
    /// Every handle is dropped.
    HandlesDropped,
    /// The peer sends an undecodable frame.
    ReadError,
}

impl Ending {
    /// Return the termination label this ending records.
    const fn reason(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::PeerEof => "peer_eof",
            Self::HandlesDropped => "handles_dropped",
            Self::ReadError => "read_error",
        }
    }
}

/// Drive one termination scenario and assert its label.
async fn ending_path(snapshotter: &Snapshotter, ending: Ending) -> Result<(), Box<dyn Error>> {
    let (client, mut peer) = duplex(4096);
    let (handle, driver) = session(client);
    let task = tokio::spawn(driver.run());
    match ending {
        Ending::Closed => handle.close(),
        Ending::PeerEof => drop(peer),
        Ending::HandlesDropped => drop(handle),
        Ending::ReadError => peer.write_all(&malformed_frame()).await?,
    }
    let outcome = timeout(WAIT, task).await??;
    if matches!(ending, Ending::ReadError) {
        check(outcome.is_err(), "a decode failure must fail run")?;
    } else {
        outcome?;
    }
    check_eq(
        termination_count(snapshotter, ending.reason()),
        1,
        ending.reason(),
    )?;
    Ok(())
}

/// A failed write records `write_error`.
async fn write_failure_path(snapshotter: &Snapshotter) -> Result<(), Box<dyn Error>> {
    let (handle, driver) = multiplex(
        FailingWriter,
        FixedHeaderFrameCodec::new(1024),
        FixedHeaderIds,
        MultiplexConfig::default(),
    );
    let task = tokio::spawn(driver.run());
    let _call = timeout(WAIT, handle.call_payload(1, Bytes::from_static(b"x"))).await?;
    let outcome = timeout(WAIT, task).await??;
    let error = match outcome {
        Ok(()) => return Err("expected a write failure".into()),
        Err(error) => error,
    };
    check(
        error.to_string().contains("write failed"),
        "the drive error is the primary cause",
    )?;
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

/// Build a session with the fixed-header adapter.
fn session(
    client: tokio::io::DuplexStream,
) -> (
    wireframe::client::MultiplexHandle<FixedHeaderFrameCodec, FixedHeaderIds>,
    wireframe::client::MultiplexDriver<
        tokio::io::DuplexStream,
        FixedHeaderFrameCodec,
        FixedHeaderIds,
    >,
) {
    multiplex(
        client,
        FixedHeaderFrameCodec::new(1024),
        FixedHeaderIds,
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
