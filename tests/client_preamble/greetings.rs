//! Unit-preamble coverage for text and server-first greetings.

use std::io;

use futures::FutureExt;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use wireframe::{
    app::{Envelope, Packet},
    client::{ClientError, PreambleExchangeError, WireframeClient},
    correlation::CorrelatableFrame,
};
use wireframe_testing::TestResult;

use crate::support::{check_eq, frame_envelope, read_greeting_line};

/// Return a rejection when the greeting does not match `expected`.
fn expect_greeting(greeting: &[u8], expected: &[u8]) -> Result<(), PreambleExchangeError> {
    if greeting == expected {
        return Ok(());
    }
    Err(PreambleExchangeError::rejected(format!(
        "unexpected greeting {greeting:?}"
    )))
}

/// A server-first text greeting split across writes needs only the unit
/// preamble and a reply handler.
#[tokio::test]
async fn unit_preamble_reads_a_split_server_greeting() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        stream.write_all(b"HELLO").await?;
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        stream.write_all(b"\n").await?;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        Ok::<(), io::Error>(())
    });

    let client = WireframeClient::builder()
        .with_preamble(())
        .on_preamble_reply(|_preamble, stream| {
            async move {
                let (greeting, leftover) = read_greeting_line(stream, 64).await?;
                expect_greeting(&greeting, b"HELLO\n")?;
                Ok(leftover)
            }
            .boxed()
        })
        .connect(addr)
        .await?;

    client.close().await;
    server.await??;
    Ok(())
}

/// A greeting coalesced with a frame must leave the frame for the framing
/// layer to replay.
#[tokio::test]
async fn unit_preamble_returns_a_frame_coalesced_with_the_greeting() -> TestResult {
    let envelope = Envelope::new(7, Some(3), vec![1, 2, 3]);
    let frame = frame_envelope(&envelope)?;
    let mut greeting_and_frame = b"+OK\n".to_vec();
    greeting_and_frame.extend_from_slice(&frame);

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        stream.write_all(&greeting_and_frame).await?;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        Ok::<(), io::Error>(())
    });

    let mut client = WireframeClient::builder()
        .with_preamble(())
        .on_preamble_reply(|_preamble, stream| {
            async move {
                let (greeting, leftover) = read_greeting_line(stream, 64).await?;
                expect_greeting(&greeting, b"+OK\n")?;
                Ok(leftover)
            }
            .boxed()
        })
        .connect(addr)
        .await?;

    let received: Envelope = client.receive().await?;
    check_eq(&received.id(), &7, "the replayed frame must keep its route")?;
    check_eq(
        &received.correlation_id(),
        &Some(3),
        "the replayed frame must keep its correlation identifier",
    )?;
    check_eq(
        &received.payload_bytes(),
        &[1, 2, 3].as_slice(),
        "the replayed frame must keep its payload",
    )?;

    client.close().await;
    server.await??;
    Ok(())
}

/// A peer that closes before the greeting delimiter is a read failure.
#[tokio::test]
async fn premature_end_of_greeting_surfaces_as_preamble_read() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        stream.write_all(b"PART").await?;
        drop(stream);
        Ok::<(), io::Error>(())
    });

    let result = WireframeClient::builder()
        .with_preamble(())
        .on_preamble_reply(|_preamble, stream| {
            async move {
                let (_greeting, leftover) = read_greeting_line(stream, 64).await?;
                Ok(leftover)
            }
            .boxed()
        })
        .connect(addr)
        .await;

    match result {
        Err(ClientError::PreambleRead(source)) => {
            check_eq(
                &source.kind(),
                &io::ErrorKind::UnexpectedEof,
                "a greeting cut short must report end-of-stream",
            )?;
        }
        other => return Err(format!("expected PreambleRead, got {other:?}").into()),
    }

    server.await??;
    Ok(())
}

/// A greeting without a delimiter beyond the size limit is a read failure.
#[tokio::test]
async fn oversized_greeting_surfaces_as_preamble_read() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        stream.write_all(b"0123456789").await?;
        std::future::pending::<()>().await;
        Ok::<(), io::Error>(())
    });

    let result = WireframeClient::builder()
        .with_preamble(())
        .on_preamble_reply(|_preamble, stream| {
            async move {
                let (_greeting, leftover) = read_greeting_line(stream, 8).await?;
                Ok(leftover)
            }
            .boxed()
        })
        .connect(addr)
        .await;

    match result {
        Err(ClientError::PreambleRead(source)) => {
            check_eq(
                &source.kind(),
                &io::ErrorKind::InvalidData,
                "an oversized greeting must be rejected as invalid data",
            )?;
        }
        other => return Err(format!("expected PreambleRead, got {other:?}").into()),
    }

    server.abort();
    Ok(())
}

/// A client-first text protocol can write a raw line from the reply handler.
#[tokio::test]
async fn unit_preamble_supports_a_client_first_raw_line() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        let mut hello = [0_u8; 6];
        stream.read_exact(&mut hello).await?;
        if hello != *b"HELLO\n" {
            return Err(io::Error::other(format!(
                "unexpected client greeting {hello:?}"
            )));
        }
        stream.write_all(b"+OK\n").await?;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        Ok::<(), io::Error>(())
    });

    let client = WireframeClient::builder()
        .with_preamble(())
        .on_preamble_reply(|_preamble, stream| {
            async move {
                stream
                    .write_all(b"HELLO\n")
                    .await
                    .map_err(PreambleExchangeError::Io)?;
                let (reply, leftover) = read_greeting_line(stream, 64).await?;
                expect_greeting(&reply, b"+OK\n")?;
                Ok(leftover)
            }
            .boxed()
        })
        .connect(addr)
        .await?;

    client.close().await;
    server.await??;
    Ok(())
}
