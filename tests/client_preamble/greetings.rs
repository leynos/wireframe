//! Unit-preamble coverage for text and server-first greetings.

use std::io::{self, Cursor};

use futures::{FutureExt, future::BoxFuture};
use rstest::rstest;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use wireframe::{
    app::{Envelope, Packet},
    client::{ClientError, PreambleExchangeError, WireframeClient},
    correlation::CorrelatableFrame,
    rewind_stream::RewindStream,
    test_helpers::ServerTaskGuard,
};
use wireframe_testing::TestResult;

use crate::support::{check_eq, frame_envelope, read_greeting_line};

/// Reply handler that reads a `HELLO\n` server greeting.
///
/// Extracted from the builder chain so the guarded body stays shallow enough
/// for Clippy's `excessive_nesting`.
fn read_hello_greeting<'a>(
    _preamble: &'a (),
    stream: &'a mut tokio::net::TcpStream,
) -> futures::future::BoxFuture<'a, Result<Vec<u8>, PreambleExchangeError>> {
    async move {
        let (greeting, leftover) = read_greeting_line(stream, 64).await?;
        expect_greeting(&greeting, b"HELLO\n")?;
        Ok(leftover)
    }
    .boxed()
}

/// Reply handler for a client-first text protocol.
///
/// Writes the client greeting, then reads the `+OK\n` reply. Extracted for the
/// same nesting reason as [`read_hello_greeting`].
fn client_first_handshake<'a>(
    _preamble: &'a (),
    stream: &'a mut tokio::net::TcpStream,
) -> futures::future::BoxFuture<'a, Result<Vec<u8>, PreambleExchangeError>> {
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
}

/// Reply handler that checks a caller-supplied greeting, then replays any
/// leftover bytes.
fn expect_greeting_handler(
    expected: Vec<u8>,
) -> impl for<'a> Fn(
    &'a (),
    &'a mut tokio::net::TcpStream,
) -> futures::future::BoxFuture<'a, Result<Vec<u8>, PreambleExchangeError>> {
    move |_preamble, stream| {
        let expected_line = expected.clone();
        async move {
            let (received_greeting, leftover) = read_greeting_line(stream, 64).await?;
            expect_greeting(&received_greeting, &expected_line)?;
            Ok(leftover)
        }
        .boxed()
    }
}

/// Reply handler that reads a greeting under a caller-supplied byte limit.
fn read_greeting_under_limit(
    limit: usize,
) -> impl for<'a> Fn(
    &'a (),
    &'a mut tokio::net::TcpStream,
) -> futures::future::BoxFuture<'a, Result<Vec<u8>, PreambleExchangeError>> {
    move |_preamble, stream| {
        async move {
            let (_greeting, leftover) = read_greeting_line(stream, limit).await?;
            Ok(leftover)
        }
        .boxed()
    }
}

/// Return a rejection when the greeting does not match `expected`.
fn expect_greeting(greeting: &[u8], expected: &[u8]) -> Result<(), PreambleExchangeError> {
    if greeting == expected {
        return Ok(());
    }
    Err(PreambleExchangeError::rejected(format!(
        "unexpected greeting {greeting:?}"
    )))
}

/// A greeting that exactly fills the example's size limit.
fn at_limit_greeting() -> Vec<u8> {
    let mut greeting = vec![b'A'; 64];
    greeting.push(b'\n');
    greeting
}

/// A greeting one byte over the limit, with its delimiter appended.
fn over_limit_greeting() -> Vec<u8> {
    let mut greeting = vec![b'A'; 65];
    greeting.push(b'\n');
    greeting
}

/// Bind a loopback listener, run `script` as the server, and drive a
/// unit-preamble client with `handler` against it.
///
/// Both unit-preamble cases differ only in the server script and the reply
/// handler, so the bind, guard, connect, close and join are shared here.
async fn run_unit_preamble_case<S, H>(script: S, handler: H) -> TestResult
where
    S: FnOnce(TcpListener) -> BoxFuture<'static, io::Result<()>>,
    H: for<'a> Fn(
            &'a (),
            &'a mut tokio::net::TcpStream,
        ) -> BoxFuture<'a, Result<Vec<u8>, PreambleExchangeError>>
        + Send
        + Sync
        + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let server = tokio::spawn(script(listener));

    let ((), server_result) = ServerTaskGuard::new(server)
        .run_and_join(async move {
            let client = WireframeClient::builder()
                .with_preamble(())
                .on_preamble_reply(handler)
                .connect(addr)
                .await?;

            client.close().await;
            Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
        })
        .await?;
    server_result?;
    Ok(())
}

/// A server-first text greeting split across writes needs only the unit
/// preamble and a reply handler.
#[tokio::test]
async fn unit_preamble_reads_a_split_server_greeting() -> TestResult {
    run_unit_preamble_case(
        |listener| {
            Box::pin(async move {
                let (mut stream, _) = listener.accept().await?;
                stream.write_all(b"HELLO").await?;
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                stream.write_all(b"\n").await?;
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                Ok(())
            })
        },
        read_hello_greeting,
    )
    .await
}

/// A greeting coalesced with a frame must leave the frame for the framing
/// layer to replay. The greeting may fill the size limit exactly.
#[rstest]
#[case::short(b"+OK\n".to_vec())]
#[case::at_limit(at_limit_greeting())]
#[tokio::test]
async fn greeting_carries_a_coalesced_frame(#[case] greeting: Vec<u8>) -> TestResult {
    let envelope = Envelope::new(7, Some(3), vec![1, 2, 3]);
    let frame = frame_envelope(&envelope)?;
    let expected_line = greeting.clone();
    let mut greeting_and_frame = greeting;
    greeting_and_frame.extend_from_slice(&frame);

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        stream.write_all(&greeting_and_frame).await?;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        Ok::<(), io::Error>(())
    });

    let ((), server_result) = ServerTaskGuard::new(server)
        .run_and_join(async move {
            let mut client = WireframeClient::builder()
                .with_preamble(())
                .on_preamble_reply(expect_greeting_handler(expected_line))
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
            Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
        })
        .await?;
    server_result?;
    Ok(())
}

/// A greeting that ends early or overruns its limit is a read failure, even
/// when the over-limit delimiter arrives in the read that crosses the limit.
#[rstest]
#[case::premature_eof(64, b"PART".to_vec(), io::ErrorKind::UnexpectedEof)]
#[case::oversized_without_delimiter(8, b"0123456789".to_vec(), io::ErrorKind::InvalidData)]
#[case::oversized_delimiter_crosses_limit(64, over_limit_greeting(), io::ErrorKind::InvalidData)]
#[tokio::test]
async fn greeting_read_failures_surface_as_preamble_read(
    #[case] limit: usize,
    #[case] greeting: Vec<u8>,
    #[case] expected_kind: io::ErrorKind,
) -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        stream.write_all(&greeting).await?;
        drop(stream);
        Ok::<(), io::Error>(())
    });

    let (result, server_result) = ServerTaskGuard::new(server)
        .run_and_join(async move {
            let result = WireframeClient::builder()
                .with_preamble(())
                .on_preamble_reply(read_greeting_under_limit(limit))
                .connect(addr)
                .await;
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(result)
        })
        .await?;

    server_result?;
    match result {
        Err(ClientError::PreambleRead(source)) => {
            check_eq(
                &source.kind(),
                &expected_kind,
                "the greeting read must report the expected failure",
            )?;
        }
        other => return Err(format!("expected PreambleRead, got {other:?}").into()),
    }

    Ok(())
}

/// A client-first text protocol can write a raw line from the reply handler.
#[tokio::test]
async fn unit_preamble_supports_a_client_first_raw_line() -> TestResult {
    run_unit_preamble_case(
        |listener| Box::pin(serve_client_first_handshake(listener)),
        client_first_handshake,
    )
    .await
}

/// Expect the client's `HELLO\n` greeting, then answer `+OK\n`.
async fn serve_client_first_handshake(listener: TcpListener) -> io::Result<()> {
    let (mut stream, _) = listener.accept().await?;
    let mut hello = [0_u8; 6];
    stream.read_exact(&mut hello).await?;
    expect_client_greeting(hello)?;
    stream.write_all(b"+OK\n").await?;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    Ok(())
}

/// Reject a client greeting other than the expected `HELLO\n`.
fn expect_client_greeting(hello: [u8; 6]) -> io::Result<()> {
    if hello == *b"HELLO\n" {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "unexpected client greeting {hello:?}"
    )))
}

/// Leftover greeting bytes replay before the source stream in order.
///
/// This is the accessor-free equivalent of the client's `RewindStream`
/// playback: a greeting read leaves `leftover`, which `RewindStream` yields
/// before whatever the source still holds.
#[tokio::test]
async fn greeting_leftover_replays_before_the_source_stream() -> TestResult {
    let mut source = Cursor::new(b"HELLO\nleftover-bytes".to_vec());
    let (greeting, leftover) = read_greeting_line(&mut source, 64)
        .await
        .map_err(|error| format!("{error}"))?;
    check_eq(
        &greeting.as_slice(),
        &b"HELLO\n".as_slice(),
        "the greeting must be returned",
    )?;

    let mut replayed = RewindStream::new(leftover, source);
    let mut played = Vec::new();
    replayed.read_to_end(&mut played).await?;
    check_eq(
        &played.as_slice(),
        &b"leftover-bytes".as_slice(),
        "the leftovers must replay in order",
    )?;
    Ok(())
}
