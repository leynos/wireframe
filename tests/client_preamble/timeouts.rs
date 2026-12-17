//! Client preamble deadline coverage.
//!
//! The paused-time tests signal from the server once the client preamble has
//! been read, so pausing the clock after that point leaves the exchange's own
//! deadline as the timer the runtime advances to.

use std::{io, time::Duration};

use futures::FutureExt;
use rstest::rstest;
use tokio::{io::AsyncReadExt, net::TcpListener, time::timeout};
use wireframe::{
    client::{ClientError, WireframeClient},
    preamble::{DEFAULT_PREAMBLE_TIMEOUT, write_preamble},
    test_helpers::ServerTaskGuard,
};
use wireframe_testing::TestResult;

use crate::support::{
    ServerAck,
    TestPreamble,
    channel_holder,
    check,
    read_acknowledgement,
    read_reply_byte,
    signalling_failure_handler,
    spawn_preamble_reader,
    take_sender,
};

/// Bound a paused-time scenario with a watchdog.
///
/// The watchdog deadline is longer than every deadline a scenario arms, so the
/// runtime advances to the scenario's own timer first. It still fires if a
/// scenario stalls without arming one.
async fn under_watchdog<F>(scenario: F) -> TestResult
where
    F: std::future::Future<Output = TestResult>,
{
    timeout(Duration::from_secs(120), scenario).await?
}

#[rstest]
#[tokio::test]
async fn client_preamble_timeout_triggers_failure() -> TestResult {
    under_watchdog(async {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let (failure_holder, failure_rx) = channel_holder::<()>();

        // Server task: accept but don't read (simulating slow server). The
        // guard owns it from spawn, so the timeout path still reaps it.
        let server = ServerTaskGuard::new(tokio::spawn(async move {
            let (_stream, _) = listener.accept().await.expect("accept");
            // Hold the connection open but don't respond.
            tokio::time::sleep(Duration::from_secs(5)).await;
        }));

        let result = WireframeClient::builder()
            .with_preamble(TestPreamble::new(1))
            .preamble_timeout(Duration::from_millis(50))
            .on_preamble_success(|_preamble, stream| {
                async move {
                    // Try to read server response - this should timeout.
                    let mut buf = [0u8; 1];
                    stream.read_exact(&mut buf).await?;
                    Ok(Vec::new())
                }
                .boxed()
            })
            .on_preamble_failure({
                let holder = failure_holder.clone();
                move |err, _stream| {
                    let signal_holder = holder.clone();
                    async move {
                        if !matches!(err, ClientError::PreambleTimeout) {
                            return Err(io::Error::other(format!(
                                "expected PreambleTimeout, got {err:?}"
                            )));
                        }
                        if let Some(tx) = take_sender(&signal_holder) {
                            let _signal_sent = tx.send(());
                        }
                        Ok(())
                    }
                    .boxed()
                }
            })
            .connect(addr)
            .await;

        check(
            matches!(&result, Err(ClientError::PreambleTimeout)),
            "expected PreambleTimeout error",
        )?;
        timeout(Duration::from_secs(1), failure_rx).await??;

        let _ = server.abort_and_join().await?;
        Ok(())
    })
    .await
}

/// A peer that accepts, reads the preamble, and then never answers must be
/// bounded by the default deadline.
#[tokio::test]
async fn default_preamble_deadline_bounds_a_silent_peer() -> TestResult {
    under_watchdog(async {
        let (addr, seen_rx, server) = spawn_preamble_reader(|stream| async move {
            let _stream = stream;
            std::future::pending::<io::Result<()>>().await
        })
        .await?;

        let started = tokio::time::Instant::now();
        let connect = tokio::spawn(async move {
            WireframeClient::builder()
                .with_preamble(TestPreamble::new(7))
                .on_preamble_success(read_reply_byte)
                .connect(addr)
                .await
        });

        seen_rx.await?;
        tokio::time::pause();
        let result = connect.await?;
        let elapsed = started.elapsed();

        check(
            matches!(&result, Err(ClientError::PreambleTimeout)),
            format!("expected the default deadline to fire, got {result:?}"),
        )?;
        check(
            elapsed >= DEFAULT_PREAMBLE_TIMEOUT,
            format!("the exchange ended at {elapsed:?}, before the default deadline"),
        )?;
        check(
            elapsed < DEFAULT_PREAMBLE_TIMEOUT + Duration::from_secs(1),
            format!("the exchange outlived the default deadline by too much: {elapsed:?}"),
        )?;

        let _ = server.abort_and_join().await?;
        Ok(())
    })
    .await
}

/// The failure callback must observe the deadline failure.
#[tokio::test]
async fn failure_handler_observes_the_default_deadline() -> TestResult {
    under_watchdog(async {
        let (addr, seen_rx, server) = spawn_preamble_reader(|stream| async move {
            let _stream = stream;
            std::future::pending::<io::Result<()>>().await
        })
        .await?;
        let (failure_holder, failure_rx) = channel_holder::<()>();

        let connect = tokio::spawn(async move {
            WireframeClient::builder()
                .with_preamble(TestPreamble::new(8))
                .on_preamble_success(read_reply_byte)
                .on_preamble_failure(signalling_failure_handler(failure_holder))
                .connect(addr)
                .await
        });

        seen_rx.await?;
        tokio::time::pause();
        let result = connect.await?;

        check(
            matches!(&result, Err(ClientError::PreambleTimeout)),
            format!("expected the default deadline to fire, got {result:?}"),
        )?;
        timeout(Duration::from_secs(1), failure_rx).await??;

        let _ = server.abort_and_join().await?;
        Ok(())
    })
    .await
}

/// Opting out must allow an acknowledgement later than the default deadline.
#[tokio::test]
async fn disabled_deadline_waits_for_a_late_acknowledgement() -> TestResult {
    under_watchdog(async {
        let late_reply = Duration::from_secs(30);
        let (addr, seen_rx, server) = spawn_preamble_reader(move |mut stream| async move {
            tokio::time::sleep(late_reply).await;
            write_preamble(&mut stream, &ServerAck { accepted: true })
                .await
                .map_err(io::Error::other)
        })
        .await?;

        let started = tokio::time::Instant::now();
        let connect = tokio::spawn(async move {
            WireframeClient::builder()
                .with_preamble(TestPreamble::new(9))
                .disable_preamble_timeout()
                .on_preamble_success(read_acknowledgement)
                .connect(addr)
                .await
        });

        seen_rx.await?;
        tokio::time::pause();
        let client = connect.await??;
        let elapsed = started.elapsed();

        check(
            elapsed >= late_reply,
            format!("the exchange ended at {elapsed:?}, before the acknowledgement was written"),
        )?;
        check(
            elapsed < late_reply + Duration::from_secs(1),
            format!("the exchange outlived the acknowledgement too long: {elapsed:?}"),
        )?;
        server.join().await??;
        client.close().await;
        Ok(())
    })
    .await
}

/// A deadline set before `with_preamble` must still bound the exchange.
#[tokio::test]
async fn deadline_set_before_with_preamble_is_kept() -> TestResult {
    under_watchdog(async {
        let custom_deadline = Duration::from_secs(2);
        let (addr, seen_rx, server) = spawn_preamble_reader(|stream| async move {
            let _stream = stream;
            std::future::pending::<io::Result<()>>().await
        })
        .await?;

        let started = tokio::time::Instant::now();
        let connect = tokio::spawn(async move {
            WireframeClient::builder()
                .preamble_timeout(custom_deadline)
                .with_preamble(TestPreamble::new(10))
                .on_preamble_success(read_reply_byte)
                .connect(addr)
                .await
        });

        seen_rx.await?;
        tokio::time::pause();
        let result = connect.await?;
        let elapsed = started.elapsed();

        check(
            matches!(&result, Err(ClientError::PreambleTimeout)),
            format!("expected the configured deadline to fire, got {result:?}"),
        )?;
        check(
            elapsed >= custom_deadline,
            format!("the exchange ended at {elapsed:?}, before the configured deadline"),
        )?;
        check(
            elapsed < DEFAULT_PREAMBLE_TIMEOUT,
            format!(
                "the exchange used the default deadline instead of the configured one: {elapsed:?}"
            ),
        )?;

        let _ = server.abort_and_join().await?;
        Ok(())
    })
    .await
}
