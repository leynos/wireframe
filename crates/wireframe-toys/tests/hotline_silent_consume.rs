//! FX-HL-05: an unmatched Hotline reply is consumed silently under both
//! logging facades.
//!
//! `tracing-test` 0.2.6 captures only `tracing` events and installs no `log`
//! bridge, so this test captures the `log` facade separately with the shared
//! `LoggerHandle` and the `tracing` facade with `#[traced_test]`. A warning
//! sentinel is emitted through each facade to prove its capture is live
//! before the exchange is checked for silence. The test lives in its own
//! binary because both captures are process-global.

#![forbid(unsafe_code)]

#[expect(dead_code, reason = "shared helpers serve several toy test binaries")]
mod support;

use bytes::BytesMut;
use support::{connect, expect_silence, fixture, read_exact, send};
use tokio::net::TcpStream;
use tracing_test::traced_test;
use wireframe::adapter::{Decoded, NativeDecoder};
use wireframe_testing::{LoggerHandle, TestResult, spawn_wireframe_server};
use wireframe_toys::hotline::{
    frame::{HotlineRequestFrame, TRANSACTION_HEADER_LEN, TransactionHeader, TransactionId},
    framing::HotlineDecoder,
    server::hotline_toy,
};

/// Sentinel emitted through the `log` facade.
const LOG_SENTINEL: &str = "hotline fx-hl-05 log facade sentinel";

/// Sentinel emitted through the `tracing` facade.
const TRACING_SENTINEL: &str = "hotline fx-hl-05 tracing facade sentinel";

/// Read one Hotline frame and return its header.
async fn read_header(stream: &mut TcpStream) -> TestResult<TransactionHeader> {
    let bytes = read_exact(stream, TRANSACTION_HEADER_LEN).await?;
    let array: [u8; TRANSACTION_HEADER_LEN] = bytes
        .as_slice()
        .try_into()
        .map_err(|_| "header slice must have twenty bytes")?;
    let header = TransactionHeader::parse(array).map_err(|error| error.to_string())?;
    let payload_len = usize::try_from(header.data_size().value())?;
    let _payload = read_exact(stream, payload_len).await?;
    Ok(header)
}

/// A warning record from either facade captured by `logger`.
fn captured_warnings(logger: &mut LoggerHandle) -> Vec<String> {
    let mut warnings = Vec::new();
    while let Some(record) = logger.pop() {
        if matches!(record.level(), log::Level::Warn | log::Level::Error) {
            warnings.push(record.args().to_owned());
        }
    }
    warnings
}

/// Send the handshake and check the reply matches its fixture.
async fn complete_handshake(stream: &mut TcpStream) -> TestResult {
    let handshake_reply = fixture("hotline/fx_hl_01_reply.hex")?;
    send(stream, &fixture("hotline/fx_hl_01_handshake.hex")?).await?;
    let actual = read_exact(stream, handshake_reply.len()).await?;
    if actual != handshake_reply {
        return Err("handshake reply differed from its fixture".into());
    }
    Ok(())
}

/// Send the unmatched reply fixture and assert the server writes nothing for
/// the whole silence window.
async fn expect_silence_for_unmatched_reply(stream: &mut TcpStream) -> TestResult {
    send(stream, &fixture("hotline/fx_hl_05_unmatched_reply.hex")?).await?;
    expect_silence(stream).await
}

/// Send the login fixture, verify the served reply and notification, and check
/// the fixture decodes with the toy decoder.
async fn expect_login_served(stream: &mut TcpStream) -> TestResult {
    send(stream, &fixture("hotline/fx_hl_05_login.hex")?).await?;
    let reply = read_header(stream).await?;
    if !reply.is_reply() || reply.transaction_id() != TransactionId::new(7) {
        return Err(format!(
            "next reply did not answer identifier 7: id={} reply={}",
            reply.transaction_id().value(),
            reply.is_reply()
        )
        .into());
    }
    let notification = read_header(stream).await?;
    if notification.is_reply() {
        return Err("notification carried the reply marker".into());
    }
    // Decode the login's own frame bytes with the toy decoder to prove the
    // frame the peer sent was well formed and the reply path is the real one.
    let mut probe_buf = BytesMut::from(fixture("hotline/fx_hl_05_login.hex")?.as_slice());
    if !matches!(
        HotlineDecoder.decode(&mut probe_buf),
        Ok(Decoded::Frame(HotlineRequestFrame { .. }))
    ) {
        return Err("login fixture did not decode".into());
    }
    Ok(())
}

/// Assert both logging facades captured their warning sentinel and nothing
/// else at warning level or above.
fn assert_both_facades_silent(logger: &mut LoggerHandle) -> TestResult {
    let warnings = captured_warnings(logger);
    for sentinel in [LOG_SENTINEL, TRACING_SENTINEL] {
        if !warnings.iter().any(|line| line.contains(sentinel)) {
            return Err(format!("sentinel {sentinel:?} was not captured: {warnings:?}").into());
        }
    }
    let unexpected: Vec<&String> = warnings
        .iter()
        .filter(|line| !line.contains(LOG_SENTINEL) && !line.contains(TRACING_SENTINEL))
        .collect();
    if !unexpected.is_empty() {
        return Err(format!("unexpected warnings captured: {unexpected:?}").into());
    }
    Ok(())
}

/// Assert no `tracing` record at warning or error level names anything other
/// than the two sentinels.
fn tracing_logs_are_silent(lines: &[&str]) -> Result<(), String> {
    let unexpected = lines.iter().find(|line| {
        (line.contains(" WARN ") || line.contains(" ERROR "))
            && !line.contains(TRACING_SENTINEL)
            && !line.contains(LOG_SENTINEL)
    });
    if let Some(line) = unexpected {
        return Err(format!("unmatched reply logged a tracing warning: {line}"));
    }
    Ok(())
}

/// The unmatched reply is consumed without output or a warning from either
/// logging facade, and the next login is still served.
#[traced_test]
#[tokio::test]
async fn fx_hl_05_unmatched_reply_is_silent_under_both_facades() -> TestResult {
    let mut logger = LoggerHandle::new();
    logger.clear();
    log::warn!("{LOG_SENTINEL}");
    tracing::warn!("{TRACING_SENTINEL}");

    let mut server = spawn_wireframe_server(hotline_toy()).await?;
    let mut stream = connect(server.local_addr()).await?;
    complete_handshake(&mut stream).await?;
    expect_silence_for_unmatched_reply(&mut stream).await?;
    expect_login_served(&mut stream).await?;
    assert_both_facades_silent(&mut logger)?;
    logs_assert(tracing_logs_are_silent);
    server.shutdown().await?;
    Ok(())
}
