//! Acceptance tests for multiplexed client sessions.
//!
//! Every session here frames with the bundled Hotline codec, whose correlation
//! key lives in the fixed frame header rather than in the payload. The peer is
//! a raw duplex stream, so the tests can assert the exact bytes on the wire as
//! well as the routing of replies.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

#[path = "client_multiplex/support.rs"]
mod support;

#[path = "client_multiplex/adapter_sharing.rs"]
mod adapter_sharing;

#[path = "client_multiplex/handle_loss.rs"]
mod handle_loss;

#[path = "client_multiplex/typed_calls.rs"]
mod typed_calls;

use std::sync::Arc;

use bytes::Bytes;
use rstest::rstest;
use support::{
    CALL_TIMEOUT,
    HEADER_LEN,
    HotlineIds,
    Session,
    check,
    check_eq,
    check_session_closed,
    frame_key,
    parse_header,
    read_frame,
    write_reply,
};
use tokio::{io::AsyncReadExt, sync::Notify, time::timeout};
use wireframe::{byte_order::write_network_u32, client::ClientError};
use wireframe_testing::TestResult;

#[tokio::test]
async fn native_header_carries_the_key_and_the_payload_is_unchanged() -> TestResult {
    let mut session = Session::new(4);
    let mut peer = session.take_peer()?;
    let handle = session.handle.clone();
    let call =
        tokio::spawn(async move { handle.call_payload(10, Bytes::from_static(b"ping")).await });

    let raw = timeout(CALL_TIMEOUT, read_frame(&mut peer)).await??;
    let header = parse_header(&raw)?;
    check_eq(header.payload_len, 4, "payload length prefix")?;
    check_eq(header.frame_len, 24, "native frame length")?;
    check_eq(header.transaction_id, 10, "header correlation key")?;
    check_eq(header.reserved, 0, "reserved header bytes stay zero")?;
    check_eq(
        raw.get(HEADER_LEN..),
        Some(b"ping".as_slice()),
        "payload bytes must be unchanged",
    )?;

    write_reply(&mut peer, 10, b"pong").await?;
    let reply = timeout(CALL_TIMEOUT, call).await???;
    check_eq(reply.transaction_id, 10, "reply key")?;
    check(
        reply.payload == Bytes::from_static(b"pong"),
        "reply payload must match",
    )?;
    check_eq(
        session.handle.pending_count(),
        0,
        "pending requests drained",
    )?;
    session.shutdown().await
}

#[tokio::test]
async fn replies_are_routed_out_of_order_to_their_waiters() -> TestResult {
    let mut session = Session::new(4);
    let mut peer = session.take_peer()?;
    let both_received = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let peer_both_received = Arc::clone(&both_received);
    let peer_release = Arc::clone(&release);
    let peer_task = tokio::spawn(async move {
        // Record the order the requests arrive in, so the replies are
        // guaranteed to leave in the opposite order whatever the scheduler
        // does with the two calling tasks.
        let first_key = frame_key(&read_frame(&mut peer).await?)?;
        let second_key = frame_key(&read_frame(&mut peer).await?)?;
        peer_both_received.notify_one();
        peer_release.notified().await;
        write_reply(&mut peer, second_key, &write_network_u32(second_key)).await?;
        write_reply(&mut peer, first_key, &write_network_u32(first_key)).await?;
        Ok::<(), std::io::Error>(())
    });

    let first_handle = session.handle.clone();
    let first = tokio::spawn(async move {
        first_handle
            .call_payload(10, Bytes::from_static(b"ten?"))
            .await
    });
    let second_handle = session.handle.clone();
    let second = tokio::spawn(async move {
        second_handle
            .call_payload(11, Bytes::from_static(b"eleven?"))
            .await
    });

    timeout(CALL_TIMEOUT, both_received.notified()).await?;
    check_eq(
        session.handle.pending_count(),
        2,
        "both requests must be outstanding before any reply",
    )?;
    release.notify_one();

    let first_reply = timeout(CALL_TIMEOUT, first).await???;
    let second_reply = timeout(CALL_TIMEOUT, second).await???;
    check_eq(
        first_reply.transaction_id,
        10,
        "first reply must match its key",
    )?;
    check(
        first_reply.payload == Bytes::copy_from_slice(&write_network_u32(10)),
        "first reply must carry the payload addressed to its key",
    )?;
    check_eq(
        second_reply.transaction_id,
        11,
        "second reply must match its key",
    )?;
    check(
        second_reply.payload == Bytes::copy_from_slice(&write_network_u32(11)),
        "second reply must carry the payload addressed to its key",
    )?;

    timeout(CALL_TIMEOUT, peer_task).await???;
    session.shutdown().await
}

#[tokio::test]
async fn dropping_one_waiter_does_not_strand_the_other() -> TestResult {
    let mut session = Session::new(4);
    let mut peer = session.take_peer()?;
    let both_received = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let late_reply = Arc::new(Notify::new());
    let peer_hold = Arc::new(Notify::new());
    let peer_both_received = Arc::clone(&both_received);
    let peer_release = Arc::clone(&release);
    let peer_late_reply = Arc::clone(&late_reply);
    let peer_hold_for_task = Arc::clone(&peer_hold);
    let peer_task = tokio::spawn(async move {
        let _first = read_frame(&mut peer).await?;
        let _second = read_frame(&mut peer).await?;
        peer_both_received.notify_one();
        peer_release.notified().await;
        write_reply(&mut peer, 11, b"survivor").await?;
        // Hold the abandoned key's reply until the test has observed it.
        peer_late_reply.notified().await;
        write_reply(&mut peer, 10, b"abandoned").await?;
        // Stay connected until the test has observed the key's release, so a
        // zero count cannot come from EOF settlement instead.
        peer_hold_for_task.notified().await;
        Ok::<(), std::io::Error>(())
    });

    let doomed_handle = session.handle.clone();
    let doomed = tokio::spawn(async move {
        doomed_handle
            .call_payload(10, Bytes::from_static(b"a"))
            .await
    });
    let survivor_handle = session.handle.clone();
    let survivor = tokio::spawn(async move {
        survivor_handle
            .call_payload(11, Bytes::from_static(b"b"))
            .await
    });

    timeout(CALL_TIMEOUT, both_received.notified()).await?;
    doomed.abort();
    let _aborted = doomed.await;
    release.notify_one();

    let survivor_reply = timeout(CALL_TIMEOUT, survivor).await???;
    check(
        survivor_reply.payload == Bytes::from_static(b"survivor"),
        "the live waiter must receive its own reply",
    )?;
    check_eq(
        session.handle.pending_count(),
        1,
        "the abandoned key stays reserved until its reply arrives",
    )?;
    late_reply.notify_one();

    timeout(CALL_TIMEOUT, async {
        while session.handle.pending_count() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    check_eq(
        session.handle.unmatched_frames(),
        1,
        "the late reply reached no waiter and is unmatched",
    )?;
    peer_hold.notify_one();
    timeout(CALL_TIMEOUT, peer_task).await???;
    session.shutdown().await
}

/// Issue one request under `key` and wait until the peer has read it.
async fn start_outstanding_call(
    session: &mut Session,
    peer: &mut tokio::io::DuplexStream,
    key: u32,
) -> TestResult<
    tokio::task::JoinHandle<Result<wireframe::codec::examples::HotlineFrame, ClientError>>,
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
    tokio::task::JoinHandle<Result<wireframe::codec::examples::HotlineFrame, ClientError>>,
    tokio::task::JoinHandle<Result<wireframe::codec::examples::HotlineFrame, ClientError>>,
)> {
    let first = start_outstanding_call(session, peer, 1).await?;
    let second = start_outstanding_call(session, peer, 2).await?;
    Ok((first, second))
}

/// Require both calls to be settled with a published session close.
async fn expect_both_settled(
    first: tokio::task::JoinHandle<Result<wireframe::codec::examples::HotlineFrame, ClientError>>,
    second: tokio::task::JoinHandle<Result<wireframe::codec::examples::HotlineFrame, ClientError>>,
) -> TestResult {
    check_session_closed(&expect_settled(first).await?, true)?;
    check_session_closed(&expect_settled(second).await?, true)?;
    Ok(())
}

/// Require the session to have settled `call` with an error.
async fn expect_settled(
    call: tokio::task::JoinHandle<Result<wireframe::codec::examples::HotlineFrame, ClientError>>,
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
async fn aborting_the_driver_settles_every_waiter() -> TestResult {
    let mut session = Session::new(4);
    let mut peer = session.take_peer()?;
    let first = start_outstanding_call(&mut session, &mut peer, 1).await?;
    let second = start_outstanding_call(&mut session, &mut peer, 2).await?;

    let driver = session.take_driver()?;
    driver.abort();
    let _aborted = driver.await;

    check_session_closed(&expect_settled(first).await?, true)?;
    check_session_closed(&expect_settled(second).await?, true)?;
    Ok(())
}

#[tokio::test]
async fn dropping_an_unpolled_driver_settles_every_waiter() -> TestResult {
    let (client, _peer) = tokio::io::duplex(4096);
    let (handle, driver) = wireframe::client::multiplex(
        client,
        wireframe::codec::examples::HotlineFrameCodec::new(1024),
        HotlineIds,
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
        wireframe::codec::examples::HotlineFrameCodec::new(1024),
        HotlineIds,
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

#[tokio::test]
async fn pending_limit_rejects_a_second_call() -> TestResult {
    let mut session = Session::new(1);
    let mut peer = session.take_peer()?;
    let handle = session.handle.clone();
    let first = tokio::spawn(async move { handle.call_payload(1, Bytes::from_static(b"a")).await });
    let _request = timeout(CALL_TIMEOUT, read_frame(&mut peer)).await??;

    match timeout(
        CALL_TIMEOUT,
        session.handle.call_payload(2, Bytes::from_static(b"b")),
    )
    .await
    {
        Ok(Err(ClientError::PendingLimitReached { limit })) => {
            check_eq(limit, 1, "pending limit")?;
        }
        Ok(other) => {
            return Err(format!("expected PendingLimitReached, got {other:?}").into());
        }
        Err(_) => {
            return Err("the over-limit call was admitted and never returned".into());
        }
    }
    check_eq(session.handle.pending_count(), 1, "one request pending")?;

    session.handle.close();
    let error = timeout(CALL_TIMEOUT, first)
        .await??
        .expect_err("close must settle the admitted call");
    check_session_closed(&error, true)?;
    session.await_driver().await
}

#[tokio::test]
async fn an_unknown_reply_key_is_counted_without_misdelivery() -> TestResult {
    let mut session = Session::new(4);
    let mut peer = session.take_peer()?;
    let handle = session.handle.clone();
    let call =
        tokio::spawn(async move { handle.call_payload(5, Bytes::from_static(b"req")).await });
    let _request = timeout(CALL_TIMEOUT, read_frame(&mut peer)).await??;

    write_reply(&mut peer, 999, b"stray").await?;
    write_reply(&mut peer, 5, b"right").await?;

    let reply = timeout(CALL_TIMEOUT, call).await???;
    check(
        reply.payload == Bytes::from_static(b"right"),
        "an unknown key must not be delivered to another waiter",
    )?;
    check_eq(session.handle.unmatched_frames(), 1, "unmatched replies")?;
    session.shutdown().await
}
