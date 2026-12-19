//! Typed rejection coverage and the legacy error mapping it contrasts with.

use std::io;

use futures::FutureExt;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use wireframe::{
    client::{ClientError, PreambleExchangeError, WireframeClient},
    preamble::read_preamble,
    test_helpers::ServerTaskGuard,
};
use wireframe_testing::TestResult;

use crate::support::{RejectedGreeting, TestPreamble, check, check_eq};

/// Bind a listener and return its address with the guarded accepting task.
///
/// The server parks after refusing the preamble, so every test reaps it with
/// [`ServerTaskGuard::abort_and_join`] rather than awaiting a task that can
/// never end on its own.
async fn spawn_refusing_listener()
-> TestResult<(std::net::SocketAddr, ServerTaskGuard<io::Result<()>>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        let _ = read_preamble::<_, TestPreamble>(&mut stream)
            .await
            .map_err(io::Error::other)?;
        stream.write_all(b"ERR 3\n").await?;
        std::future::pending::<()>().await;
        Ok::<(), io::Error>(())
    });
    Ok((addr, ServerTaskGuard::new(server)))
}

/// Read the six-byte refusal line and return the protocol status digit.
async fn reject_with_status(
    stream: &mut (impl AsyncRead + Unpin),
) -> Result<Vec<u8>, PreambleExchangeError> {
    let mut reply = [0_u8; 6];
    if let Err(error) = stream.read_exact(&mut reply).await {
        return Err(PreambleExchangeError::Io(error));
    }
    let status = reply
        .get(4)
        .copied()
        .map_or(0, |byte| byte.wrapping_sub(b'0'));
    Err(PreambleExchangeError::rejected(RejectedGreeting(status)))
}

/// Read the six bytes, then return a legacy refusal I/O error.
async fn refuse_with_io(stream: &mut (impl AsyncRead + Unpin)) -> io::Result<Vec<u8>> {
    let mut reply = [0_u8; 6];
    stream.read_exact(&mut reply).await?;
    Err(io::Error::other("legacy refusal"))
}

/// Join the parked refusing server and preserve its error when aborted.
fn check_aborted_server(outcome: Option<io::Result<()>>) -> TestResult {
    match outcome {
        None | Some(Ok(())) => Ok(()),
        Some(Err(error)) => Err(format!("server failed: {error}").into()),
    }
}

/// Exercise a reply handler that rejects with protocol-defined status data.
async fn exercise_reply_handler_rejection(addr: std::net::SocketAddr) -> TestResult {
    let result = WireframeClient::builder()
        .with_preamble(TestPreamble::new(11))
        .on_preamble_reply(|_preamble, stream| reject_with_status(stream).boxed())
        .connect(addr)
        .await;

    match result {
        Err(ClientError::PreambleRejected(source)) => {
            let status = source
                .downcast_ref::<RejectedGreeting>()
                .expect("the rejection must retain its protocol payload");
            check_eq(&status.0, &3, "the protocol status must be unchanged")?;
        }
        other => return Err(format!("expected PreambleRejected, got {other:?}").into()),
    }
    Ok(())
}

/// Which callback produces the I/O error under test.
#[derive(Clone, Copy)]
enum IoErrorHandler {
    /// A legacy success handler that fails after reading the refusal.
    Legacy,
    /// A typed reply handler that returns a short-reply I/O error.
    Reply,
}

/// Exercise a callback I/O error and check it stays a preamble read error.
async fn exercise_handler_io_error(
    addr: std::net::SocketAddr,
    handler: IoErrorHandler,
) -> TestResult {
    let builder = match handler {
        IoErrorHandler::Legacy => WireframeClient::builder()
            .with_preamble(TestPreamble::new(12))
            .on_preamble_success(|_preamble, stream| refuse_with_io(stream).boxed()),
        IoErrorHandler::Reply => WireframeClient::builder()
            .with_preamble(TestPreamble::new(13))
            .on_preamble_reply(|_preamble, _stream| {
                async move { Err(PreambleExchangeError::Io(io::Error::other("short reply"))) }
                    .boxed()
            }),
    };
    let result = builder.connect(addr).await;

    let (expected, description) = match handler {
        IoErrorHandler::Legacy => ("legacy refusal", "the legacy I/O error must be preserved"),
        IoErrorHandler::Reply => (
            "short reply",
            "the reply handler's I/O error must be preserved",
        ),
    };
    match result {
        Err(ClientError::PreambleRead(source)) => {
            check(source.to_string() == expected, description)?;
        }
        other => return Err(format!("expected PreambleRead, got {other:?}").into()),
    }
    Ok(())
}

/// A reply handler can reject with protocol-defined data, and the caller can
/// match it without downcasting an I/O error.
#[tokio::test]
async fn reply_handler_rejection_surfaces_preamble_rejected() -> TestResult {
    let (addr, server) = spawn_refusing_listener().await?;
    let ((), joined) = server
        .run_and_abort(async move { exercise_reply_handler_rejection(addr).await })
        .await?;
    check_aborted_server(joined)
}

/// A legacy `io::Error` handler must not quietly gain the rejection meaning.
#[tokio::test]
async fn legacy_handler_io_error_stays_preamble_read() -> TestResult {
    let (addr, server) = spawn_refusing_listener().await?;
    let ((), joined) = server
        .run_and_abort(async move { exercise_handler_io_error(addr, IoErrorHandler::Legacy).await })
        .await?;
    check_aborted_server(joined)
}

/// A reply handler's I/O failure maps to the read error, as a legacy handler's
/// does.
#[tokio::test]
async fn reply_handler_io_error_maps_to_preamble_read() -> TestResult {
    let (addr, server) = spawn_refusing_listener().await?;
    let ((), joined) = server
        .run_and_abort(async move { exercise_handler_io_error(addr, IoErrorHandler::Reply).await })
        .await?;
    check_aborted_server(joined)
}
