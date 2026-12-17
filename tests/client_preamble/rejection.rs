//! Typed rejection coverage and the legacy error mapping it contrasts with.

use std::io;

use futures::FutureExt;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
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

/// A reply handler can reject with protocol-defined data, and the caller can
/// match it without downcasting an I/O error.
#[tokio::test]
async fn reply_handler_rejection_surfaces_preamble_rejected() -> TestResult {
    let (addr, server) = spawn_refusing_listener().await?;

    let result = WireframeClient::builder()
        .with_preamble(TestPreamble::new(11))
        .on_preamble_reply(|_preamble, stream| {
            async move {
                let mut reply = [0_u8; 6];
                stream
                    .read_exact(&mut reply)
                    .await
                    .map_err(PreambleExchangeError::Io)?;
                let status = reply
                    .get(4)
                    .copied()
                    .map_or(0, |byte| byte.wrapping_sub(b'0'));
                Err(PreambleExchangeError::rejected(RejectedGreeting(status)))
            }
            .boxed()
        })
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

    if let Some(server_result) = server.abort_and_join().await? {
        server_result?;
    }
    Ok(())
}

/// A legacy `io::Error` handler must not quietly gain the rejection meaning.
#[tokio::test]
async fn legacy_handler_io_error_stays_preamble_read() -> TestResult {
    let (addr, server) = spawn_refusing_listener().await?;

    let result = WireframeClient::builder()
        .with_preamble(TestPreamble::new(12))
        .on_preamble_success(|_preamble, stream| {
            async move {
                let mut reply = [0_u8; 6];
                stream.read_exact(&mut reply).await?;
                Err(io::Error::other("legacy refusal"))
            }
            .boxed()
        })
        .connect(addr)
        .await;

    match result {
        Err(ClientError::PreambleRead(source)) => {
            check(
                source.to_string() == "legacy refusal",
                "the legacy I/O error must be preserved",
            )?;
        }
        other => return Err(format!("expected PreambleRead, got {other:?}").into()),
    }

    if let Some(server_result) = server.abort_and_join().await? {
        server_result?;
    }
    Ok(())
}

/// A reply handler's I/O failure maps to the read error, as a legacy handler's
/// does.
#[tokio::test]
async fn reply_handler_io_error_maps_to_preamble_read() -> TestResult {
    let (addr, server) = spawn_refusing_listener().await?;

    let result = WireframeClient::builder()
        .with_preamble(TestPreamble::new(13))
        .on_preamble_reply(|_preamble, _stream| {
            async move { Err(PreambleExchangeError::Io(io::Error::other("short reply"))) }.boxed()
        })
        .connect(addr)
        .await;

    match result {
        Err(ClientError::PreambleRead(source)) => {
            check(
                source.to_string() == "short reply",
                "the reply handler's I/O error must be preserved",
            )?;
        }
        other => return Err(format!("expected PreambleRead, got {other:?}").into()),
    }

    if let Some(server_result) = server.abort_and_join().await? {
        server_result?;
    }
    Ok(())
}
