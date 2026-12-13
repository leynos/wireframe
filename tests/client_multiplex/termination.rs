//! Termination and close-fence tests for the multiplexed client.

use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use bytes::Bytes;
use rstest::rstest;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    time::timeout,
};
use wireframe::{
    WireframeError,
    byte_order::write_network_u32,
    client::{ClientError, MultiplexConfig, multiplex},
    codec::examples::FixedHeaderFrameCodec,
};
use wireframe_testing::TestResult;

use crate::support::{
    CALL_TIMEOUT,
    FixedHeaderIds,
    Session,
    check,
    check_eq,
    check_session_closed,
    read_frame,
    write_reply,
};

/// Issue one request under `key` and wait until the peer has read it.
async fn start_outstanding_call(
    session: &mut Session,
    peer: &mut tokio::io::DuplexStream,
    key: u32,
) -> TestResult<
    tokio::task::JoinHandle<Result<wireframe::codec::examples::FixedHeaderFrame, ClientError>>,
> {
    let handle = session.handle.clone();
    let call =
        tokio::spawn(async move { handle.call_payload(key, Bytes::from_static(b"x")).await });
    let _request = timeout(CALL_TIMEOUT, read_frame(peer)).await??;
    Ok(call)
}

/// Start two published requests and return their join handles.
async fn start_two_outstanding_calls(
    session: &mut Session,
    peer: &mut tokio::io::DuplexStream,
) -> TestResult<(
    tokio::task::JoinHandle<Result<wireframe::codec::examples::FixedHeaderFrame, ClientError>>,
    tokio::task::JoinHandle<Result<wireframe::codec::examples::FixedHeaderFrame, ClientError>>,
)> {
    let first = start_outstanding_call(session, peer, 1).await?;
    let second = start_outstanding_call(session, peer, 2).await?;
    Ok((first, second))
}

/// Require both calls to be settled with a published session close.
async fn expect_both_settled(
    first: tokio::task::JoinHandle<
        Result<wireframe::codec::examples::FixedHeaderFrame, ClientError>,
    >,
    second: tokio::task::JoinHandle<
        Result<wireframe::codec::examples::FixedHeaderFrame, ClientError>,
    >,
) -> TestResult {
    check_session_closed(&expect_settled(first).await?, true)?;
    check_session_closed(&expect_settled(second).await?, true)?;
    Ok(())
}

/// Require the session to have settled `call` with an error.
async fn expect_settled(
    call: tokio::task::JoinHandle<
        Result<wireframe::codec::examples::FixedHeaderFrame, ClientError>,
    >,
) -> TestResult<ClientError> {
    match timeout(CALL_TIMEOUT, call).await?? {
        Ok(_) => Err("the session must settle the waiter with an error".into()),
        Err(error) => Ok(error),
    }
}

/// How a multiplexed session is terminated in the settlement test.
#[derive(Clone, Copy, Debug)]
enum Termination {
    /// The peer closes its stream.
    PeerEof,
    /// The host aborts the driver task.
    DriverAbort,
}

#[rstest]
#[case::peer_eof(Termination::PeerEof)]
#[case::driver_abort(Termination::DriverAbort)]
#[tokio::test]
async fn every_termination_settles_every_waiter(#[case] termination: Termination) -> TestResult {
    let mut session = Session::new(4);
    let mut peer = session.take_peer()?;
    let (first, second) = start_two_outstanding_calls(&mut session, &mut peer).await?;

    match termination {
        Termination::PeerEof => drop(peer),
        Termination::DriverAbort => {
            let driver = session.take_driver()?;
            driver.abort();
            let _aborted = driver.await;
        }
    }

    expect_both_settled(first, second).await?;
    session.await_driver().await
}

#[tokio::test]
async fn close_settles_every_waiter() -> TestResult {
    let mut session = Session::new(4);
    let mut peer = session.take_peer()?;
    let first_handle = session.handle.clone();
    let first =
        tokio::spawn(async move { first_handle.call_payload(1, Bytes::from_static(b"a")).await });
    let second_handle = session.handle.clone();
    let second = tokio::spawn(async move {
        second_handle
            .call_payload(2, Bytes::from_static(b"b"))
            .await
    });
    let _first = timeout(CALL_TIMEOUT, read_frame(&mut peer)).await??;
    let _second = timeout(CALL_TIMEOUT, read_frame(&mut peer)).await??;

    session.handle.close();

    let first_error = timeout(CALL_TIMEOUT, first)
        .await??
        .expect_err("close must settle the first waiter");
    let second_error = timeout(CALL_TIMEOUT, second)
        .await??
        .expect_err("close must settle the second waiter");
    check_session_closed(&first_error, true)?;
    check_session_closed(&second_error, true)?;
    session.await_driver().await
}

#[tokio::test]
async fn dropping_an_unpolled_driver_settles_every_waiter() -> TestResult {
    let (client, _peer) = tokio::io::duplex(4096);
    let (handle, driver) = wireframe::client::multiplex(
        client,
        wireframe::codec::examples::FixedHeaderFrameCodec::new(1024),
        FixedHeaderIds,
        wireframe::client::MultiplexConfig::default(),
    );
    let first_handle = handle.clone();
    let first =
        tokio::spawn(async move { first_handle.call_payload(1, Bytes::from_static(b"x")).await });
    let second_handle = handle.clone();
    let second = tokio::spawn(async move {
        second_handle
            .call_payload(2, Bytes::from_static(b"y"))
            .await
    });
    timeout(CALL_TIMEOUT, async {
        while handle.pending_count() != 2 {
            tokio::task::yield_now().await;
        }
    })
    .await?;

    drop(driver);

    check_session_closed(
        &timeout(CALL_TIMEOUT, first)
            .await??
            .expect_err("dropping an unpolled driver must settle the first waiter"),
        false,
    )?;
    check_session_closed(
        &timeout(CALL_TIMEOUT, second)
            .await??
            .expect_err("dropping an unpolled driver must settle the second waiter"),
        false,
    )?;
    Ok(())
}

#[tokio::test]
async fn a_close_fence_wins_over_ready_work() -> TestResult {
    let (client, mut peer) = tokio::io::duplex(4096);
    let (handle, driver) = wireframe::client::multiplex(
        client,
        wireframe::codec::examples::FixedHeaderFrameCodec::new(1024),
        FixedHeaderIds,
        wireframe::client::MultiplexConfig::default(),
    );
    let call_handle = handle.clone();
    let call =
        tokio::spawn(async move { call_handle.call_payload(1, Bytes::from_static(b"x")).await });
    timeout(CALL_TIMEOUT, async {
        while handle.pending_count() != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await?;

    // A reply is ready in the transport before the driver is polled.
    write_reply(&mut peer, 1, b"early").await?;
    handle.close();
    let driver_task = tokio::spawn(driver.run());

    let error = timeout(CALL_TIMEOUT, call)
        .await??
        .expect_err("the ready reply must not resolve a fenced waiter");
    check_session_closed(&error, false)?;
    let outcome = timeout(CALL_TIMEOUT, driver_task).await??;
    outcome?;

    // The queued request never reached the wire.
    let mut written = Vec::new();
    timeout(CALL_TIMEOUT, peer.read_to_end(&mut written)).await??;
    check_eq(
        written.len(),
        0,
        "the fence must prevent the queued request from being written",
    )?;
    Ok(())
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

#[tokio::test]
async fn a_decode_failure_settles_waiters_and_fails_the_driver() -> TestResult {
    let mut session = Session::new(4);
    let mut peer = session.take_peer()?;
    let (first, second) = start_two_outstanding_calls(&mut session, &mut peer).await?;

    // Declared payload length 4, declared frame length 99: inconsistent.
    let mut malformed = Vec::new();
    malformed.extend_from_slice(&write_network_u32(4));
    malformed.extend_from_slice(&write_network_u32(99));
    malformed.extend_from_slice(&write_network_u32(0));
    malformed.extend_from_slice(&[0_u8; 8]);
    peer.write_all(&malformed).await?;

    check_session_closed(&expect_settled(first).await?, true)?;
    check_session_closed(&expect_settled(second).await?, true)?;
    let driver = session.take_driver()?;
    let outcome = timeout(CALL_TIMEOUT, driver).await??;
    check(outcome.is_err(), "the decode failure must fail run")?;
    Ok(())
}

#[tokio::test]
async fn a_write_failure_settles_the_waiter_and_fails_the_driver() -> TestResult {
    let (handle, driver) = multiplex(
        FailingWriter,
        FixedHeaderFrameCodec::new(1024),
        FixedHeaderIds,
        MultiplexConfig::default(),
    );
    let driver_task = tokio::spawn(driver.run());
    let error = timeout(
        CALL_TIMEOUT,
        handle.call_payload(1, Bytes::from_static(b"x")),
    )
    .await?
    .expect_err("the write failure must settle the waiter");
    check_session_closed(&error, true)?;
    let outcome = timeout(CALL_TIMEOUT, driver_task).await??;
    check(outcome.is_err(), "the write failure must fail run")?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn the_writer_close_is_bounded() -> TestResult {
    let (client, mut peer) = tokio::io::duplex(64);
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
    timeout(CALL_TIMEOUT, async {
        while handle.pending_count() != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    let mut first_byte = [0_u8; 1];
    timeout(CALL_TIMEOUT, peer.read_exact(&mut first_byte)).await??;

    handle.close();

    // The peer never reads the rest of the frame, so the final flush blocks.
    // Paused time advances to the writer deadline rather than hanging. This
    // window tracks `WRITER_CLOSE_TIMEOUT`: five seconds, well inside the
    // thirty-second outer bound.
    let started = tokio::time::Instant::now();
    let outcome = timeout(Duration::from_secs(30), driver_task).await??;
    let elapsed = started.elapsed();
    check(
        elapsed >= Duration::from_secs(5) && elapsed < Duration::from_secs(6),
        "the flush must wait for the writer deadline",
    )?;
    match outcome {
        Err(ClientError::Wireframe(WireframeError::Io(error))) => {
            check(
                error.kind() == io::ErrorKind::TimedOut,
                "the flush must report a timed-out shutdown",
            )?;
        }
        other => return Err(format!("expected a timed-out shutdown, got {other:?}").into()),
    }
    let _settled = timeout(CALL_TIMEOUT, call).await??;
    Ok(())
}

#[tokio::test]
async fn pending_limit_reports_the_configured_bound() -> TestResult {
    let session = Session::new(3);
    check_eq(
        session.handle.pending_limit(),
        3,
        "configured pending limit",
    )?;
    Ok(())
}
