//! Loopback fixture tests for the Modbus TCP toy.
//!
//! Every request and reply pair comes from hand-authored hex fixtures under
//! `tests/data/modbus`; the server is reached over a real loopback socket
//! through the shared server harness.

#![forbid(unsafe_code)]

#[expect(dead_code, reason = "shared helpers serve several toy test binaries")]
mod support;

use std::sync::Arc;

use bytes::BytesMut;
use rstest::rstest;
use support::{
    IO_TIMEOUT,
    RecordingObserver,
    assert_bytes_equal,
    connect,
    fixture,
    read_exact,
    read_to_end,
    send,
};
use tokio::{sync::Notify, time::timeout};
use tracing_test::traced_test;
use wireframe::{
    adapter::{Decoded, FrameLimits, NativeApp, NativeDecoder, NativeFraming},
    server::WireframeServer,
};
use wireframe_testing::{TestResult, spawn_wireframe_server};
use wireframe_toys::modbus::{
    adapter::ModbusAdapter,
    frame::{ModbusFrameError, ModbusPdu, ModbusRequestFrame, ModbusResponseFrame, UnitId},
    framing::{ModbusDecoder, ModbusEncoder, ModbusFraming},
    handler::{ModbusHandler, ModbusObserver, RegisterBank},
    server::{modbus_toy, modbus_toy_with},
};

/// Start the default Modbus toy server or return its configuration error.
async fn start_default() -> TestResult<wireframe_testing::RunningWireframeServer> {
    let server = modbus_toy().map_err(|error| error.to_string())?;
    spawn_wireframe_server(server).await
}

#[rstest]
#[case::fx_mb_01("modbus/fx_mb_01_request.hex", "modbus/fx_mb_01_reply.hex")]
#[case::fx_mb_02("modbus/fx_mb_02_request.hex", "modbus/fx_mb_02_reply.hex")]
#[case::fx_mb_03("modbus/fx_mb_03_request.hex", "modbus/fx_mb_03_reply.hex")]
#[case::fx_mb_04_address(
    "modbus/fx_mb_04_address_request.hex",
    "modbus/fx_mb_04_address_reply.hex"
)]
#[case::fx_mb_04_quantity(
    "modbus/fx_mb_04_quantity_request.hex",
    "modbus/fx_mb_04_quantity_reply.hex"
)]
#[case::fx_mb_05_zero("modbus/fx_mb_05_zero_request.hex", "modbus/fx_mb_05_zero_reply.hex")]
#[case::fx_mb_05_max("modbus/fx_mb_05_max_request.hex", "modbus/fx_mb_05_max_reply.hex")]
#[case::fx_mb_10_write_out_of_range(
    "modbus/fx_mb_10_write_out_of_range_request.hex",
    "modbus/fx_mb_10_write_out_of_range_reply.hex"
)]
#[tokio::test]
async fn modbus_fixtures_round_trip(#[case] request: &str, #[case] reply: &str) -> TestResult {
    let mut server = start_default().await?;
    let mut stream = connect(server.local_addr()).await?;
    let expected = fixture(reply)?;
    send(&mut stream, &fixture(request)?).await?;
    let actual = read_exact(&mut stream, expected.len()).await?;
    assert_bytes_equal(&actual, &expected)?;
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn fx_mb_06_handler_sees_context_but_not_transaction_id() -> TestResult {
    let observer = Arc::new(RecordingObserver::default());
    let trait_observer: Arc<dyn ModbusObserver> = observer.clone();
    let handler = ModbusHandler::with_observer(trait_observer);
    let configured = modbus_toy_with(handler).map_err(|error| error.to_string())?;
    let mut server = spawn_wireframe_server(configured).await?;
    let mut stream = connect(server.local_addr()).await?;
    let client_addr = stream.local_addr()?;
    let expected = fixture("modbus/fx_mb_06_reply.hex")?;
    send(&mut stream, &fixture("modbus/fx_mb_06_request.hex")?).await?;
    let actual = read_exact(&mut stream, expected.len()).await?;
    assert_bytes_equal(&actual, &expected)?;

    let observations = observer.observations()?;
    let [observation] = observations.as_slice() else {
        return Err(format!("expected one observation, got {}", observations.len()).into());
    };
    if observation.connection_id.is_none() {
        return Err("handler did not see the connection identifier".into());
    }
    if observation.peer_addr != Some(client_addr) {
        return Err(format!(
            "handler saw peer {:?}, expected {client_addr}",
            observation.peer_addr
        )
        .into());
    }
    if !observation.has_register_bank {
        return Err("handler did not receive the lent register bank".into());
    }
    if observation.unit_id != UnitId::new(0x22) {
        return Err(format!("handler saw unit {:?}", observation.unit_id).into());
    }
    let expected_pdu = ModbusPdu::new(vec![0x03, 0x00, 0x00, 0x00, 0x01]);
    if observation.pdu != expected_pdu {
        return Err(format!("handler saw PDU {:?}", observation.pdu).into());
    }
    server.shutdown().await?;
    Ok(())
}

#[traced_test]
#[tokio::test]
async fn fx_mb_07_malformed_input_closes_without_reply_and_warns() -> TestResult {
    let requests = [
        "modbus/fx_mb_07_protocol_request.hex",
        "modbus/fx_mb_07_length_request.hex",
    ];
    for request in requests {
        let mut server = start_default().await?;
        let mut stream = connect(server.local_addr()).await?;
        send(&mut stream, &fixture(request)?).await?;
        let output = read_to_end(&mut stream).await?;
        if !output.is_empty() {
            return Err(format!("malformed input produced {} bytes", output.len()).into());
        }
        server.shutdown().await?;
    }
    let expected = "native connection terminated with a session error";
    logs_assert(|lines: &[&str]| {
        let count = lines
            .iter()
            .filter(|line| line.contains(" WARN ") && line.contains(expected))
            .count();
        if count >= requests.len() {
            Ok(())
        } else {
            Err(format!(
                "malformed input logged {count} session warnings: {lines:?}"
            ))
        }
    });
    Ok(())
}

#[tokio::test]
async fn fx_mb_09_write_then_read_returns_stored_register() -> TestResult {
    let write_request = fixture("modbus/fx_mb_02_request.hex")?;
    let write_reply = fixture("modbus/fx_mb_02_reply.hex")?;
    let read_request = fixture("modbus/fx_mb_09_read_request.hex")?;
    let read_reply = fixture("modbus/fx_mb_09_read_reply.hex")?;
    let mut server = start_default().await?;
    let mut stream = connect(server.local_addr()).await?;
    send(&mut stream, &write_request).await?;
    let echoed = read_exact(&mut stream, write_reply.len()).await?;
    assert_bytes_equal(&echoed, &write_reply)?;
    send(&mut stream, &read_request).await?;
    let actual = read_exact(&mut stream, read_reply.len()).await?;
    assert_bytes_equal(&actual, &read_reply)?;
    server.shutdown().await?;
    Ok(())
}

/// Observe the real decoder waiting for the rest of the split header.
/// A TCP flush alone cannot prevent the two writes arriving together.
#[derive(Clone)]
struct SplitProbe {
    prefix: Vec<u8>,
    observed: Arc<Notify>,
}

impl NativeDecoder for SplitProbe {
    type Frame = ModbusRequestFrame;
    type Error = ModbusFrameError;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Decoded<Self::Frame>, Self::Error> {
        let decoded = ModbusDecoder.decode(src)?;
        if matches!(decoded, Decoded::NeedMoreBytes) && src.as_ref() == self.prefix.as_slice() {
            self.observed.notify_one();
        }
        Ok(decoded)
    }
}

impl NativeFraming for SplitProbe {
    type Inbound = ModbusRequestFrame;
    type Outbound = ModbusResponseFrame;
    type Decoder = Self;
    type Encoder = ModbusEncoder;

    fn decoder(&self) -> Self { self.clone() }

    fn encoder(&self) -> ModbusEncoder { ModbusEncoder }

    fn limits(&self) -> FrameLimits { ModbusFraming::default().limits() }
}

#[tokio::test]
async fn fx_mb_08_two_requests_coalesced_in_one_write_reply_in_order() -> TestResult {
    let request_one = fixture("modbus/fx_mb_01_request.hex")?;
    let request_two = fixture("modbus/fx_mb_02_request.hex")?;
    let reply_one = fixture("modbus/fx_mb_01_reply.hex")?;
    let reply_two = fixture("modbus/fx_mb_02_reply.hex")?;
    let mut server = start_default().await?;
    let mut stream = connect(server.local_addr()).await?;
    let mut coalesced = request_one;
    coalesced.extend_from_slice(&request_two);
    send(&mut stream, &coalesced).await?;
    let first = read_exact(&mut stream, reply_one.len()).await?;
    assert_bytes_equal(&first, &reply_one)?;
    let second = read_exact(&mut stream, reply_two.len()).await?;
    assert_bytes_equal(&second, &reply_two)?;
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn fx_mb_08_one_request_split_across_two_writes() -> TestResult {
    let request = fixture("modbus/fx_mb_01_request.hex")?;
    let expected = fixture("modbus/fx_mb_01_reply.hex")?;
    let (first, second) = request.split_at(5);
    let observed = Arc::new(Notify::new());
    let probe = SplitProbe {
        prefix: first.to_vec(),
        observed: observed.clone(),
    };
    let app = NativeApp::new(ModbusAdapter::new(), probe, ModbusHandler::new())
        .on_connection_setup(|| async { RegisterBank::new() })
        .map_err(|error| error.to_string())?;
    let mut server = spawn_wireframe_server(WireframeServer::new(move || app.clone())).await?;
    let mut stream = connect(server.local_addr()).await?;
    send(&mut stream, first).await?;
    timeout(IO_TIMEOUT, observed.notified()).await?;
    send(&mut stream, second).await?;
    let actual = read_exact(&mut stream, expected.len()).await?;
    assert_bytes_equal(&actual, &expected)?;
    server.shutdown().await?;
    Ok(())
}

/// Malformed data and a missing connection bank have different exception
/// codes. Keep the transaction and unit visible in the exact wire oracle.
#[rstest]
#[case::short_read(&[0x12, 0x34, 0, 0, 0, 5, 7, 3, 0, 0, 0], true, 0x83, 3)]
#[case::short_write(&[0x12, 0x34, 0, 0, 0, 5, 7, 6, 0, 0, 0], true, 0x86, 3)]
#[case::long_read(&[0x12, 0x34, 0, 0, 0, 7, 7, 3, 0, 0, 0, 1, 0], true, 0x83, 3)]
#[case::long_write(&[0x12, 0x34, 0, 0, 0, 7, 7, 6, 0, 0, 0, 1, 0], true, 0x86, 3)]
#[case::read_without_bank(&[0x12, 0x34, 0, 0, 0, 6, 7, 3, 0, 0, 0, 1], false, 0x83, 2)]
#[case::write_without_bank(&[0x12, 0x34, 0, 0, 0, 6, 7, 6, 0, 0, 0, 1], false, 0x86, 2)]
#[tokio::test]
async fn register_request_errors_return_exact_exceptions(
    #[case] request: &[u8],
    #[case] has_bank: bool,
    #[case] function: u8,
    #[case] exception: u8,
) -> TestResult {
    let mut server = if has_bank {
        start_default().await?
    } else {
        let app = NativeApp::new(
            ModbusAdapter::new(),
            ModbusFraming::default(),
            ModbusHandler::new(),
        );
        spawn_wireframe_server(WireframeServer::new(move || app.clone())).await?
    };
    let mut stream = connect(server.local_addr()).await?;
    send(&mut stream, request).await?;
    let expected = [0x12, 0x34, 0, 0, 0, 3, 7, function, exception];
    let actual = read_exact(&mut stream, expected.len()).await?;
    assert_bytes_equal(&actual, &expected)?;
    server.shutdown().await?;
    Ok(())
}
