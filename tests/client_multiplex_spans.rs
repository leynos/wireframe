//! Multiplex spans record their key and result.
//!
//! A layer captures span and event fields with their level and span, so the
//! tests can check the call and session spans without depending on subscriber
//! text output.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use bytes::Bytes;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf, duplex},
    time::timeout,
};
use tokio_util::codec::Encoder;
use wireframe::{
    client::{FrameCorrelation, MultiplexConfig, multiplex},
    codec::{
        FrameCodec,
        examples::{FixedHeaderFrame, FixedHeaderFrameCodec},
    },
};
use wireframe_testing::TestResult;

#[path = "common/fallible_assertions/check.rs"]
mod fallible_check;
#[path = "common/fallible_assertions/check_eq.rs"]
mod fallible_check_eq;
#[path = "client_multiplex_spans/support.rs"]
mod support;

use fallible_check::check;
use fallible_check_eq::check_eq;
use support::{has_field, has_warning_in_span, install, log};

/// Bound every wait so a routing bug fails instead of hanging.
const WAIT: Duration = Duration::from_secs(5);
/// Bytes in a fixed-header frame header.
const HEADER_LEN: usize = 20;

/// Test-local adapter over the fixed-header frame's transaction identifier.
#[derive(Clone)]
struct FixedHeaderIds;

impl FrameCorrelation for FixedHeaderIds {
    type Frame = FixedHeaderFrame;
    type Key = u32;

    fn stamp_key(&self, frame: &mut FixedHeaderFrame, key: &u32) { frame.transaction_id = *key; }

    fn reply_key(&self, frame: &FixedHeaderFrame) -> Option<u32> { Some(frame.transaction_id) }
}

/// A transport that never reads and fails shutdown; writes can also fail.
struct FailingWriter {
    /// Whether a write reports an error.
    fail_write: bool,
}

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
        buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.fail_write {
            Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "write failed",
            )))
        } else {
            Poll::Ready(Ok(buffer.len()))
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Err(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "shutdown failed",
        )))
    }
}

/// Write one reply frame for `key`.
async fn write_reply(peer: &mut tokio::io::DuplexStream, key: u32, payload: &[u8]) -> TestResult {
    let codec = FixedHeaderFrameCodec::new(1024);
    let mut encoder = codec.encoder();
    let mut buffer = bytes::BytesMut::new();
    encoder.encode(
        FixedHeaderFrame {
            transaction_id: key,
            payload: Bytes::copy_from_slice(payload),
        },
        &mut buffer,
    )?;
    peer.write_all(&buffer).await?;
    Ok(())
}

#[tokio::test]
async fn a_successful_call_records_its_key_and_ok_result() -> TestResult {
    let log = log();
    let _guard = install(&log);

    let (client, mut peer) = duplex(4096);
    let (handle, driver) = multiplex(
        client,
        FixedHeaderFrameCodec::new(1024),
        FixedHeaderIds,
        MultiplexConfig::default(),
    );
    let driver_task = tokio::spawn(async move { driver.run().await });
    let call_handle = handle.clone();
    let call =
        tokio::spawn(async move { call_handle.call_payload(7, Bytes::from_static(b"x")).await });
    let mut request = [0_u8; HEADER_LEN + 1];
    timeout(WAIT, peer.read_exact(&mut request)).await??;
    write_reply(&mut peer, 7, b"y").await?;

    let reply = timeout(WAIT, call).await???;
    check(
        reply.payload == Bytes::from_static(b"y"),
        "the reply must reach its waiter",
    )?;
    handle.close();
    let outcome = timeout(WAIT, driver_task).await??;
    outcome?;

    check(
        has_field(&log, "multiplex_call", "key", "7"),
        "the call span must record its key",
    )?;
    check(
        has_field(&log, "multiplex_call", "result", "ok"),
        "the successful call must record an ok result",
    )?;
    check(
        has_field(&log, "multiplex_session", "result", "ok"),
        "the session span must record its result",
    )?;
    Ok(())
}

#[tokio::test]
async fn a_failed_call_records_an_error_result() -> TestResult {
    let log = log();
    let _guard = install(&log);

    let (client, _peer) = duplex(4096);
    let (handle, _driver) = multiplex(
        client,
        FixedHeaderFrameCodec::new(1024),
        FixedHeaderIds,
        MultiplexConfig::default(),
    );
    handle.close();
    let outcome = handle.call_payload(9, Bytes::from_static(b"x")).await;
    check(outcome.is_err(), "the closed session must reject the call")?;

    check_eq(
        has_field(&log, "multiplex_call", "result", "err"),
        true,
        "a rejected call must record an error result",
    )?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_shutdown_timeout_warns_inside_the_session_span() -> TestResult {
    let log = log();
    let _guard = install(&log);

    let (client, mut peer) = duplex(64);
    let (handle, driver) = multiplex(
        client,
        FixedHeaderFrameCodec::new(1024),
        FixedHeaderIds,
        MultiplexConfig::default(),
    );
    let driver_task = tokio::spawn(driver.run());
    let call_handle = handle.clone();
    let call = tokio::spawn(async move {
        call_handle
            .call_payload(1, Bytes::from(vec![0_u8; 512]))
            .await
    });
    timeout(WAIT, async {
        while handle.pending_count() != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    let mut first_byte = [0_u8; 1];
    timeout(WAIT, peer.read_exact(&mut first_byte)).await??;

    handle.close();
    let outcome = timeout(Duration::from_secs(30), driver_task).await??;
    check(outcome.is_err(), "the shutdown timeout must fail run")?;
    let _settled = timeout(WAIT, call).await??;

    check(
        has_warning_in_span(&log, "multiplex_session", "shutdown timed out"),
        "the shutdown timeout must warn inside the session span",
    )?;
    check(
        has_field(&log, "multiplex_session", "result", "err"),
        "a shutdown timeout must record an error session result",
    )?;
    Ok(())
}
#[tokio::test]
async fn a_shutdown_failure_warns_inside_the_session_span() -> TestResult {
    let log = log();
    let _guard = install(&log);

    let (handle, driver) = multiplex(
        FailingWriter { fail_write: false },
        FixedHeaderFrameCodec::new(1024),
        FixedHeaderIds,
        MultiplexConfig::default(),
    );
    let task = tokio::spawn(driver.run());
    drop(handle);
    let outcome = timeout(WAIT, task).await??;
    check(outcome.is_err(), "the shutdown failure must fail run")?;

    check(
        has_warning_in_span(&log, "multiplex_session", "shutdown failed"),
        "the shutdown failure must warn inside the session span",
    )?;
    check(
        has_field(&log, "multiplex_session", "result", "err"),
        "a shutdown failure must record an error session result",
    )?;
    Ok(())
}

#[tokio::test]
async fn a_drive_error_stays_primary_when_shutdown_fails() -> TestResult {
    let log = log();
    let _guard = install(&log);

    let (handle, driver) = multiplex(
        FailingWriter { fail_write: true },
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
        "the drive error must remain primary",
    )?;
    check(
        has_warning_in_span(&log, "multiplex_session", "shutdown failed"),
        "the shutdown failure must still warn inside the session span",
    )?;
    check(
        has_field(&log, "multiplex_session", "result", "err"),
        "the combined failure must record an error session result",
    )?;
    Ok(())
}

#[path = "client_multiplex_spans/call_results.rs"]
mod call_results;
