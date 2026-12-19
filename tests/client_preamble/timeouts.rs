//! Client preamble deadline coverage.
//!
//! The paused-time tests signal from the server once the client preamble has
//! been read, so pausing the clock after that point leaves the exchange's own
//! deadline as the timer the runtime advances to.

use std::{io, time::Duration};

use futures::{FutureExt, future::BoxFuture};
use rstest::rstest;
use tokio::{io::AsyncReadExt, net::TcpListener, time::timeout};
use wireframe::{
    client::{ClientError, WireframeClient, WireframeClientBuilder},
    preamble::{DEFAULT_PREAMBLE_TIMEOUT, write_preamble},
    test_helpers::ServerTaskGuard,
};
use wireframe_testing::{TestError, TestResult};

use crate::support::{
    Holder,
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

/// Check that the failure callback observed the timeout and signal once.
fn check_timeout_failure(err: &ClientError, holder: &Holder<()>) -> io::Result<()> {
    if !matches!(err, ClientError::PreambleTimeout) {
        return Err(io::Error::other(format!(
            "expected PreambleTimeout, got {err:?}"
        )));
    }
    if let Some(tx) = take_sender(holder) {
        let _signal_sent = tx.send(());
    }
    Ok(())
}

/// Build the failure handler that checks the timeout error and signals once.
fn timeout_failure_handler(
    holder: Holder<()>,
) -> impl for<'a> Fn(&'a ClientError, &'a mut tokio::net::TcpStream) -> BoxFuture<'a, io::Result<()>>
{
    move |err, _stream| std::future::ready(check_timeout_failure(err, &holder)).boxed()
}

/// Connect with a short deadline and observe the timeout failure callback.
async fn run_timeout_exchange(
    addr: std::net::SocketAddr,
    failure_holder: Holder<()>,
    failure_rx: tokio::sync::oneshot::Receiver<()>,
) -> TestResult {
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
        .on_preamble_failure(timeout_failure_handler(failure_holder))
        .connect(addr)
        .await;

    check(
        matches!(&result, Err(ClientError::PreambleTimeout)),
        "expected PreambleTimeout error",
    )?;
    timeout(Duration::from_secs(1), failure_rx).await??;
    Ok(())
}

/// How the silent-peer deadline is configured.
#[derive(Clone, Copy)]
enum SilentDeadline {
    /// Use the client's default preamble deadline.
    Default,
    /// Set `deadline` before selecting the preamble.
    Configured(Duration),
}

impl SilentDeadline {
    /// Apply this case's timeout ordering to the client builder.
    fn configure(self, builder: WireframeClientBuilder) -> WireframeClientBuilder {
        match self {
            Self::Default => builder,
            Self::Configured(deadline) => builder.preamble_timeout(deadline),
        }
    }

    /// Preamble version sent by this case.
    fn preamble_version(self) -> u16 {
        match self {
            Self::Default => 7,
            Self::Configured(_) => 10,
        }
    }

    /// Shortest elapsed time the case accepts.
    fn expected(self) -> Duration {
        match self {
            Self::Default => DEFAULT_PREAMBLE_TIMEOUT,
            Self::Configured(deadline) => deadline,
        }
    }

    /// Longest elapsed time the case accepts.
    fn upper_bound(self) -> Duration {
        match self {
            Self::Default => DEFAULT_PREAMBLE_TIMEOUT + Duration::from_secs(1),
            Self::Configured(_) => DEFAULT_PREAMBLE_TIMEOUT,
        }
    }

    /// Diagnostic name for this case's deadline.
    fn label(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Configured(_) => "configured",
        }
    }
}

/// A peer that accepts the preamble and never answers must time out.
async fn silent_peer_times_out(case: SilentDeadline) -> TestResult {
    let (addr, seen_rx, server) = spawn_preamble_reader(|stream| async move {
        let _stream = stream;
        std::future::pending::<io::Result<()>>().await
    })
    .await?;

    let ((), server_result) = server
        .run_and_abort(async move {
            let started = tokio::time::Instant::now();
            let builder = case.configure(WireframeClient::builder());
            let connect = tokio::spawn(async move {
                builder
                    .with_preamble(TestPreamble::new(case.preamble_version()))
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
                format!(
                    "expected the {} deadline to fire, got {result:?}",
                    case.label()
                ),
            )?;
            check(
                elapsed >= case.expected(),
                format!(
                    "the exchange ended at {elapsed:?}, before the {} deadline",
                    case.label()
                ),
            )?;
            check(
                elapsed < case.upper_bound(),
                format!(
                    "the exchange outlived the {} deadline by too much: {elapsed:?}",
                    case.label()
                ),
            )?;
            Ok::<(), TestError>(())
        })
        .await?;
    if let Some(server_outcome) = server_result {
        server_outcome?;
    }
    Ok(())
}

#[rstest]
#[tokio::test]
async fn client_preamble_timeout_triggers_failure() -> TestResult {
    under_watchdog(Box::pin(client_preamble_timeout_triggers_failure_scenario())).await
}

async fn client_preamble_timeout_triggers_failure_scenario() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let (failure_holder, failure_rx) = channel_holder::<()>();

    // Server task: accept but don't read (simulating slow server). The
    // guard owns it from spawn, so the timeout path still reaps it.
    let server = ServerTaskGuard::new(tokio::spawn(async move {
        let (_stream, _) = listener.accept().await?;
        // Hold the connection open but don't respond.
        tokio::time::sleep(Duration::from_secs(5)).await;
        Ok::<(), io::Error>(())
    }));

    let ((), server_result) = server
        .run_and_abort(async move {
            Box::pin(run_timeout_exchange(addr, failure_holder, failure_rx)).await
        })
        .await?;
    if let Some(server_outcome) = server_result {
        server_outcome?;
    }
    Ok(())
}

/// A peer that accepts, reads the preamble, and then never answers must be
/// bounded by the default deadline.
#[tokio::test]
async fn default_preamble_deadline_bounds_a_silent_peer() -> TestResult {
    under_watchdog(silent_peer_times_out(SilentDeadline::Default)).await
}

/// The failure callback must observe the deadline failure.
#[tokio::test]
async fn failure_handler_observes_the_default_deadline() -> TestResult {
    under_watchdog(failure_handler_observes_the_default_deadline_scenario()).await
}

async fn failure_handler_observes_the_default_deadline_scenario() -> TestResult {
    let (addr, seen_rx, server) = spawn_preamble_reader(|stream| async move {
        let _stream = stream;
        std::future::pending::<io::Result<()>>().await
    })
    .await?;
    let (failure_holder, failure_rx) = channel_holder::<()>();

    let ((), server_result) = server
        .run_and_abort(async move {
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
            Ok::<(), TestError>(())
        })
        .await?;
    if let Some(server_outcome) = server_result {
        server_outcome?;
    }
    Ok(())
}

/// Opting out must allow an acknowledgement later than the default deadline.
#[tokio::test]
async fn disabled_deadline_waits_for_a_late_acknowledgement() -> TestResult {
    under_watchdog(disabled_deadline_waits_for_a_late_acknowledgement_scenario()).await
}

async fn disabled_deadline_waits_for_a_late_acknowledgement_scenario() -> TestResult {
    let late_reply = Duration::from_secs(30);
    let (addr, seen_rx, server) = spawn_preamble_reader(move |mut stream| async move {
        tokio::time::sleep(late_reply).await;
        write_preamble(&mut stream, &ServerAck { accepted: true })
            .await
            .map_err(io::Error::other)
    })
    .await?;

    let ((), server_result) = server
        .run_and_join(async move {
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
                format!(
                    "the exchange ended at {elapsed:?}, before the acknowledgement was written"
                ),
            )?;
            check(
                elapsed < late_reply + Duration::from_secs(1),
                format!("the exchange outlived the acknowledgement too long: {elapsed:?}"),
            )?;
            client.close().await;
            Ok::<(), TestError>(())
        })
        .await?;
    server_result?;
    Ok(())
}

/// A deadline set before `with_preamble` must still bound the exchange.
#[tokio::test]
async fn deadline_set_before_with_preamble_is_kept() -> TestResult {
    let custom_deadline = Duration::from_secs(2);
    under_watchdog(silent_peer_times_out(SilentDeadline::Configured(
        custom_deadline,
    )))
    .await
}
