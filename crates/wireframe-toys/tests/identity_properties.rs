//! Identifier-preservation properties for both toys.
//!
//! The request bytes are built here from the specification layouts, never by
//! a toy encoder. Each reply must echo the transaction identifier, and for
//! Modbus the unit identifier, as the exact big-endian token the peer sent.

#![forbid(unsafe_code)]

#[expect(dead_code, reason = "shared helpers serve several toy test binaries")]
mod support;

use proptest::prelude::*;
use rstest::rstest;
use support::{connect, read_exact, send};
use wireframe_testing::{TestResult, spawn_wireframe_server};
use wireframe_toys::{hotline::server::hotline_toy, modbus::server::modbus_toy};

/// Encode a two-byte request or identifier field.
#[expect(
    clippy::big_endian_bytes,
    reason = "both protocols use network byte order"
)]
const fn network_u16(value: u16) -> [u8; 2] { value.to_be_bytes() }

/// Encode a Hotline transaction identifier or size word.
#[expect(clippy::big_endian_bytes, reason = "Hotline uses network byte order")]
const fn network_u32(value: u32) -> [u8; 4] { value.to_be_bytes() }

/// Build a Modbus Read Holding Registers request for one register at address
/// zero and exchange it for the reply.
async fn modbus_read(tx: u16, unit: u8) -> TestResult<Vec<u8>> {
    let configured = modbus_toy().map_err(|error| error.to_string())?;
    let mut server = spawn_wireframe_server(configured).await?;
    let mut stream = connect(server.local_addr()).await?;
    let mut request = Vec::new();
    request.extend_from_slice(&network_u16(tx));
    request.extend_from_slice(&[0x00, 0x00]);
    request.extend_from_slice(&network_u16(6));
    request.push(unit);
    request.extend_from_slice(&[0x03, 0x00, 0x00, 0x00, 0x01]);
    send(&mut stream, &request).await?;
    let reply = read_exact(&mut stream, 11).await?;
    server.shutdown().await?;
    Ok(reply)
}

/// Build a Hotline login request with `id` and exchange it for the direct
/// reply after completing the handshake.
async fn hotline_login(id: u32) -> TestResult<Vec<u8>> {
    let mut server = spawn_wireframe_server(hotline_toy()).await?;
    let mut stream = connect(server.local_addr()).await?;
    let mut handshake = Vec::from(*b"TRTPHOTL");
    handshake.extend_from_slice(&[0x00, 0x01, 0x00, 0x02]);
    send(&mut stream, &handshake).await?;
    let _handshake_reply = read_exact(&mut stream, 8).await?;
    let mut request = Vec::from([0x00, 0x00]);
    request.extend_from_slice(&network_u16(107));
    request.extend_from_slice(&network_u32(id));
    request.extend_from_slice(&network_u32(0));
    request.extend_from_slice(&network_u32(2));
    request.extend_from_slice(&network_u32(2));
    request.extend_from_slice(&[0x00, 0x00]);
    send(&mut stream, &request).await?;
    let reply = read_exact(&mut stream, 22).await?;
    server.shutdown().await?;
    Ok(reply)
}

/// Run `future` on a fresh single-threaded runtime.
fn run<F, Fut>(future: F) -> TestResult<Vec<u8>>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = TestResult<Vec<u8>>>,
{
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("runtime build failed: {error}"))?;
    runtime.block_on(future())
}

#[rstest]
#[case::zero(0x0000, 0x00)]
#[case::max(0xffff, 0xff)]
#[tokio::test]
async fn modbus_boundary_identifiers_are_echoed(#[case] tx: u16, #[case] unit: u8) -> TestResult {
    let reply = modbus_read(tx, unit).await?;
    if reply.get(..2) != Some(network_u16(tx).as_slice()) {
        return Err(format!("reply {reply:02x?} did not echo transaction {tx:#06x}").into());
    }
    if reply.get(6) != Some(&unit) {
        return Err(format!("reply {reply:02x?} did not echo unit {unit:#04x}").into());
    }
    Ok(())
}

#[rstest]
#[case::zero(0)]
#[case::max(u32::MAX)]
#[tokio::test]
async fn hotline_boundary_identifiers_are_echoed(#[case] id: u32) -> TestResult {
    let reply = hotline_login(id).await?;
    if reply.get(4..8) != Some(network_u32(id).as_slice()) {
        return Err(format!("reply {reply:02x?} did not echo identifier {id:#010x}").into());
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn modbus_preserves_transaction_and_unit_identifiers(
        tx in any::<u16>(),
        unit in any::<u8>(),
    ) {
        let reply = run(|| modbus_read(tx, unit)).expect("modbus exchange");
        let tx_bytes = network_u16(tx);
        prop_assert_eq!(reply.get(..2), Some(tx_bytes.as_slice()));
        prop_assert_eq!(reply.get(6), Some(&unit));
    }

    #[test]
    fn hotline_preserves_transaction_identifier(id in any::<u32>()) {
        let reply = run(|| hotline_login(id)).expect("hotline exchange");
        let id_bytes = network_u32(id);
        prop_assert_eq!(reply.get(4..8), Some(id_bytes.as_slice()));
    }
}
