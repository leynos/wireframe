//! Loopback fixture tests for the Hotline toy.
//!
//! Connections complete the twelve-byte handshake first, then exchange the
//! hand-authored transactions under `tests/data/hotline`. A login produces a
//! direct reply followed by a server notification carrying its own identifier
//! from the per-connection counter.

#![forbid(unsafe_code)]

#[expect(dead_code, reason = "shared helpers serve several toy test binaries")]
mod support;

use bytes::BytesMut;
use rstest::rstest;
use support::{
    assert_bytes_equal,
    connect,
    expect_silence,
    fixture,
    read_exact,
    read_to_end,
    send,
};
use tokio::net::TcpStream;
use tracing_test::traced_test;
use wireframe::adapter::{Decoded, NativeDecoder};
use wireframe_testing::{TestResult, spawn_wireframe_server};
use wireframe_toys::hotline::{
    frame::{
        HotlineRequestFrame,
        TRANSACTION_HEADER_LEN,
        TRANSACTION_NOTIFICATION,
        TransactionHeader,
        TransactionId,
    },
    framing::HotlineDecoder,
    server::hotline_toy,
};

/// Start the Hotline toy server.
async fn start_server() -> TestResult<wireframe_testing::RunningWireframeServer> {
    spawn_wireframe_server(hotline_toy()).await
}

/// Connect and complete the handshake, checking the server's reply fixture.
async fn connect_handshaken(addr: std::net::SocketAddr) -> TestResult<(TcpStream, Vec<u8>)> {
    let mut stream = connect(addr).await?;
    let reply = fixture("hotline/fx_hl_01_reply.hex")?;
    send(&mut stream, &fixture("hotline/fx_hl_01_handshake.hex")?).await?;
    let actual = read_exact(&mut stream, reply.len()).await?;
    assert_bytes_equal(&actual, &reply)?;
    Ok((stream, reply))
}

/// Read one complete frame and decode it as an inbound transaction.
async fn read_frame(stream: &mut TcpStream) -> TestResult<HotlineRequestFrame> {
    let header_bytes = read_exact(stream, TRANSACTION_HEADER_LEN).await?;
    let array: [u8; TRANSACTION_HEADER_LEN] = header_bytes
        .as_slice()
        .try_into()
        .map_err(|_| "header slice must have twenty bytes")?;
    let header = TransactionHeader::parse(array).map_err(|error| error.to_string())?;
    let payload_len = usize::try_from(header.data_size().value())?;
    let payload = read_exact(stream, payload_len).await?;
    let mut buf = BytesMut::from(header_bytes.as_slice());
    buf.extend_from_slice(&payload);
    let decoded = HotlineDecoder
        .decode(&mut buf)
        .map_err(|error| error.to_string())?;
    let Decoded::Frame(frame) = decoded else {
        return Err("complete frame was not decoded".into());
    };
    Ok(frame)
}

/// Exchange one request fixture and assert the reply equals its fixture.
async fn exchange_reply(
    server: &wireframe_testing::RunningWireframeServer,
    request: &str,
    reply: &str,
) -> TestResult<TcpStream> {
    let (mut stream, _) = connect_handshaken(server.local_addr()).await?;
    let expected = fixture(reply)?;
    send(&mut stream, &fixture(request)?).await?;
    let actual = read_exact(&mut stream, expected.len()).await?;
    assert_bytes_equal(&actual, &expected)?;
    Ok(stream)
}

/// Assert the next frame is a server notification with `expected_id`.
async fn assert_notification(stream: &mut TcpStream, expected_id: u32) -> TestResult {
    let frame = read_frame(stream).await?;
    let header = frame.header();
    if header.is_reply() {
        return Err("notification carried the reply marker".into());
    }
    if header.transaction_type() != TRANSACTION_NOTIFICATION {
        return Err(format!("notification type {:?}", header.transaction_type()).into());
    }
    if header.transaction_id() != TransactionId::new(expected_id) {
        return Err(format!(
            "notification identifier {}, expected {expected_id}",
            header.transaction_id().value()
        )
        .into());
    }
    if frame.payload().as_bytes() != [0, 0] {
        return Err(format!("notification payload {:?}", frame.payload()).into());
    }
    Ok(())
}

#[tokio::test]
async fn fx_hl_01_handshake_receives_status_zero_reply() -> TestResult {
    let mut server = start_server().await?;
    let (_stream, _) = connect_handshaken(server.local_addr()).await?;
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn fx_02_login_receives_direct_reply_and_notification() -> TestResult {
    let mut server = start_server().await?;
    let mut stream = exchange_reply(
        &server,
        "hotline/fx_hl_02_login.hex",
        "hotline/fx_hl_02_reply.hex",
    )
    .await?;
    assert_notification(&mut stream, 1).await?;
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn fx_hl_03_login_and_notification_keep_independent_identifiers() -> TestResult {
    let mut server = start_server().await?;
    let (mut stream, _) = connect_handshaken(server.local_addr()).await?;
    let reply = fixture("hotline/fx_hl_03_reply.hex")?;
    let notification = fixture("hotline/fx_hl_03_notification.hex")?;
    send(&mut stream, &fixture("hotline/fx_hl_03_login.hex")?).await?;
    let actual_reply = read_exact(&mut stream, reply.len()).await?;
    assert_bytes_equal(&actual_reply, &reply)?;
    let actual_notification = read_exact(&mut stream, notification.len()).await?;
    assert_bytes_equal(&actual_notification, &notification)?;
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn fx_hl_04_zero_and_maximum_identifiers_are_echoed() -> TestResult {
    let mut server = start_server().await?;
    let (mut stream, _) = connect_handshaken(server.local_addr()).await?;

    let zero_reply = fixture("hotline/fx_hl_04_zero_reply.hex")?;
    send(&mut stream, &fixture("hotline/fx_hl_04_zero_login.hex")?).await?;
    let actual_zero = read_exact(&mut stream, zero_reply.len()).await?;
    assert_bytes_equal(&actual_zero, &zero_reply)?;
    assert_notification(&mut stream, 1).await?;

    let max_reply = fixture("hotline/fx_hl_04_max_reply.hex")?;
    send(&mut stream, &fixture("hotline/fx_hl_04_max_login.hex")?).await?;
    let actual_max = read_exact(&mut stream, max_reply.len()).await?;
    assert_bytes_equal(&actual_max, &max_reply)?;
    assert_notification(&mut stream, 2).await?;

    server.shutdown().await?;
    Ok(())
}

#[traced_test]
#[tokio::test]
async fn fx_hl_05_unmatched_reply_is_consumed_silently() -> TestResult {
    let mut server = start_server().await?;
    let (mut stream, _) = connect_handshaken(server.local_addr()).await?;
    send(
        &mut stream,
        &fixture("hotline/fx_hl_05_unmatched_reply.hex")?,
    )
    .await?;
    expect_silence(&mut stream).await?;
    let reply = fixture("hotline/fx_hl_05_reply.hex")?;
    send(&mut stream, &fixture("hotline/fx_hl_05_login.hex")?).await?;
    let actual = read_exact(&mut stream, reply.len()).await?;
    assert_bytes_equal(&actual, &reply)?;
    logs_assert(|lines: &[&str]| {
        lines
            .iter()
            .find(|line| line.contains(" WARN ") || line.contains(" ERROR "))
            .map_or(Ok(()), |line| {
                Err(format!("unmatched reply logged a warning: {line}"))
            })
    });
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn fx_hl_06_unknown_type_receives_status_one_and_field_100() -> TestResult {
    let mut server = start_server().await?;
    let _stream = exchange_reply(
        &server,
        "hotline/fx_hl_06_request.hex",
        "hotline/fx_hl_06_reply.hex",
    )
    .await?;
    server.shutdown().await?;
    Ok(())
}

#[rstest]
#[case::zero_sizes("hotline/fx_hl_07_zero_sizes.hex")]
#[case::fragmented("hotline/fx_hl_07_fragmented.hex")]
#[tokio::test]
async fn fx_hl_07_malformed_transaction_closes_connection(#[case] request: &str) -> TestResult {
    let mut server = start_server().await?;
    let (mut stream, _) = connect_handshaken(server.local_addr()).await?;
    send(&mut stream, &fixture(request)?).await?;
    let output = read_to_end(&mut stream).await?;
    if !output.is_empty() {
        return Err(format!("malformed transaction produced {} bytes", output.len()).into());
    }
    server.shutdown().await?;
    Ok(())
}
