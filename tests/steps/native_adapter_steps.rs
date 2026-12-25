//! Steps driving the native adapter BDD scenarios over real sockets.

use rstest_bdd_macros::{given, then, when};
use wireframe_testing::TestResult;
use wireframe_toys::modbus::frame::{ModbusPdu, UnitId};

use crate::fixtures::native_adapter::{HotlineFrame, NativeAdapterWorld};

#[given("a running Modbus TCP toy server")]
async fn start_modbus(native_adapter_world: &mut NativeAdapterWorld) -> TestResult {
    native_adapter_world.start_modbus().await
}

#[given("a running Modbus TCP toy server with a recording handler")]
async fn start_modbus_recording(native_adapter_world: &mut NativeAdapterWorld) -> TestResult {
    native_adapter_world.start_modbus_recording().await
}

#[given("a running Hotline toy server with a completed handshake")]
async fn start_hotline(native_adapter_world: &mut NativeAdapterWorld) -> TestResult {
    native_adapter_world.start_hotline().await
}

#[when("a peer sends the read-holding-registers fixture with transaction 1 and unit 0x11")]
async fn send_read_fixture(native_adapter_world: &mut NativeAdapterWorld) -> TestResult {
    native_adapter_world
        .exchange_fixture("modbus/fx_mb_01_request.hex", "modbus/fx_mb_01_reply.hex")
        .await
}

#[when("a peer sends a request for unsupported function 0x2B")]
async fn send_unsupported_function(native_adapter_world: &mut NativeAdapterWorld) -> TestResult {
    native_adapter_world
        .exchange_fixture("modbus/fx_mb_03_request.hex", "modbus/fx_mb_03_reply.hex")
        .await
}

#[when("a peer sends read requests with transactions 0x0000 and 0xFFFF")]
async fn send_boundary_transactions(native_adapter_world: &mut NativeAdapterWorld) -> TestResult {
    native_adapter_world
        .exchange_fixture(
            "modbus/fx_mb_05_zero_request.hex",
            "modbus/fx_mb_05_zero_reply.hex",
        )
        .await?;
    native_adapter_world
        .exchange_fixture(
            "modbus/fx_mb_05_max_request.hex",
            "modbus/fx_mb_05_max_reply.hex",
        )
        .await
}

#[when("a peer sends a login transaction with identifier 1")]
async fn send_login_one(native_adapter_world: &mut NativeAdapterWorld) -> TestResult {
    native_adapter_world
        .send_fixture("hotline/fx_hl_03_login.hex")
        .await?;
    native_adapter_world.read_hotline_frame().await?;
    native_adapter_world.read_hotline_frame().await
}

#[when("a peer sends a reply frame that matches no request")]
async fn send_unmatched_reply(native_adapter_world: &mut NativeAdapterWorld) -> TestResult {
    native_adapter_world
        .send_fixture("hotline/fx_hl_05_unmatched_reply.hex")
        .await?;
    native_adapter_world.expect_silence().await
}

#[when("the peer then sends a login transaction with identifier 7")]
async fn send_login_seven(native_adapter_world: &mut NativeAdapterWorld) -> TestResult {
    native_adapter_world
        .send_fixture("hotline/fx_hl_05_login.hex")
        .await?;
    native_adapter_world.read_hotline_frame().await?;
    native_adapter_world.read_hotline_frame().await
}

#[when("a peer sends a header whose protocol identifier is 1")]
async fn send_bad_protocol(native_adapter_world: &mut NativeAdapterWorld) -> TestResult {
    native_adapter_world
        .send_fixture("modbus/fx_mb_07_protocol_request.hex")
        .await?;
    native_adapter_world.read_to_close().await
}

#[when("a peer sends the read-holding-registers fixture for unit 0x11")]
async fn send_read_for_handler(native_adapter_world: &mut NativeAdapterWorld) -> TestResult {
    native_adapter_world
        .exchange_fixture("modbus/fx_mb_01_request.hex", "modbus/fx_mb_01_reply.hex")
        .await
}

#[then("the reply bytes equal the Modbus read reply fixture")]
fn reply_fixture_matches(native_adapter_world: &NativeAdapterWorld) -> TestResult {
    native_adapter_world.assert_last_reply_fixture("modbus/fx_mb_01_reply.hex")
}

#[then("the reply carries transaction 1 and unit 0x11")]
fn reply_carries_transaction_and_unit(native_adapter_world: &NativeAdapterWorld) -> TestResult {
    let reply = native_adapter_world.last_reply()?;
    if reply.get(..2) != Some([0, 1].as_slice()) {
        return Err(format!("reply {reply:02x?} did not carry transaction 1").into());
    }
    if reply.get(6) != Some(&0x11) {
        return Err(format!("reply {reply:02x?} did not carry unit 0x11").into());
    }
    Ok(())
}

#[then("the reply function code is 0xAB")]
fn reply_function_code(native_adapter_world: &NativeAdapterWorld) -> TestResult {
    let reply = native_adapter_world.last_reply()?;
    if reply.get(7) != Some(&0xab) {
        return Err(format!("reply {reply:02x?} did not have function code 0xAB").into());
    }
    Ok(())
}

#[then("the reply exception code is 0x01")]
fn reply_exception_code(native_adapter_world: &NativeAdapterWorld) -> TestResult {
    let reply = native_adapter_world.last_reply()?;
    if reply.get(8) != Some(&0x01) {
        return Err(format!("reply {reply:02x?} did not have exception code 0x01").into());
    }
    Ok(())
}

#[then("each reply carries its own transaction identifier")]
fn replies_carry_own_transactions(native_adapter_world: &NativeAdapterWorld) -> TestResult {
    let expected = [(0_u8, 0_u8), (0xff, 0xff)];
    let replies = native_adapter_world.replies();
    if replies.len() != expected.len() {
        return Err(format!("expected two replies, got {}", replies.len()).into());
    }
    for (reply, (high, low)) in replies.iter().zip(expected) {
        if reply.get(..2) != Some([high, low].as_slice()) {
            return Err(format!("reply {reply:02x?} did not carry {high:02x}{low:02x}").into());
        }
    }
    Ok(())
}

/// Check the two Hotline frames are a reply and a notification for identifier 1.
fn hotline_pair(frames: &[HotlineFrame]) -> Result<(&HotlineFrame, &HotlineFrame), String> {
    let [reply, notification] = frames else {
        return Err(format!("expected two frames, got {}", frames.len()));
    };
    Ok((reply, notification))
}

#[then("a direct reply arrives with identifier 1, reply marker 1 and type 0")]
fn direct_reply_arrives(native_adapter_world: &NativeAdapterWorld) -> TestResult {
    let (reply, _) = hotline_pair(native_adapter_world.frames())?;
    if !reply.is_reply {
        return Err(format!("first frame {reply:?} lacked the reply marker").into());
    }
    if reply.transaction_id != 1 || reply.transaction_type != 0 {
        return Err(format!(
            "reply carried identifier {} and type {}",
            reply.transaction_id, reply.transaction_type
        )
        .into());
    }
    Ok(())
}

#[then("a notification arrives with identifier 1 and reply marker 0")]
fn notification_arrives(native_adapter_world: &NativeAdapterWorld) -> TestResult {
    let (_, notification) = hotline_pair(native_adapter_world.frames())?;
    if notification.is_reply {
        return Err(format!("second frame {notification:?} carried the reply marker").into());
    }
    if notification.transaction_id != 1 || notification.transaction_type != 108 {
        return Err(format!(
            "notification carried identifier {} and type {}",
            notification.transaction_id, notification.transaction_type
        )
        .into());
    }
    Ok(())
}

#[then("the only reply frame received answers identifier 7")]
fn only_reply_answers_seven(native_adapter_world: &NativeAdapterWorld) -> TestResult {
    if !native_adapter_world.silence_checked() {
        return Err("the unmatched reply was not checked for silence".into());
    }
    let replies: Vec<HotlineFrame> = native_adapter_world
        .frames()
        .iter()
        .copied()
        .filter(|frame| frame.is_reply)
        .collect();
    let [reply] = replies.as_slice() else {
        return Err(format!("expected one reply frame, got {}", replies.len()).into());
    };
    if reply.transaction_id != 7 {
        return Err(format!("reply answered identifier {}", reply.transaction_id).into());
    }
    Ok(())
}

#[then("no warning was logged")]
fn no_warning_logged(native_adapter_world: &NativeAdapterWorld) -> TestResult {
    let warnings = native_adapter_world.warnings()?;
    if warnings.is_empty() {
        return Ok(());
    }
    Err(format!("warning output was captured:\n{warnings}").into())
}

#[then("the connection closes")]
fn connection_closes(native_adapter_world: &NativeAdapterWorld) -> TestResult {
    if native_adapter_world.closed_output().is_some() {
        return Ok(());
    }
    Err("the connection did not close".into())
}

#[then("no reply bytes were received")]
fn no_reply_bytes(native_adapter_world: &NativeAdapterWorld) -> TestResult {
    let output = native_adapter_world
        .closed_output()
        .ok_or("connection output was not read")?;
    if output.is_empty() {
        return Ok(());
    }
    Err(format!("received {} bytes before close", output.len()).into())
}

#[then(
    "the handler observed the peer address, a connection identifier, the setup value and unit 0x11"
)]
fn handler_observed_fields(native_adapter_world: &NativeAdapterWorld) -> TestResult {
    let observations = native_adapter_world.observations()?;
    let [observation] = observations.as_slice() else {
        return Err(format!("expected one observation, got {}", observations.len()).into());
    };
    if observation.connection_id.is_none() {
        return Err("handler did not observe a connection identifier".into());
    }
    if observation.peer_addr != native_adapter_world.peer_addr() {
        return Err(format!(
            "handler observed peer {:?}, expected {:?}",
            observation.peer_addr,
            native_adapter_world.peer_addr()
        )
        .into());
    }
    if !observation.has_register_bank {
        return Err("handler did not observe the setup register bank".into());
    }
    if observation.unit_id != UnitId::new(0x11) {
        return Err(format!("handler observed unit {:?}", observation.unit_id).into());
    }
    Ok(())
}

#[then("the handler did not observe the transaction identifier")]
fn handler_did_not_observe_transaction(native_adapter_world: &NativeAdapterWorld) -> TestResult {
    let observations = native_adapter_world.observations()?;
    let [observation] = observations.as_slice() else {
        return Err(format!("expected one observation, got {}", observations.len()).into());
    };
    let expected_pdu = ModbusPdu::new(vec![0x03, 0x00, 0x00, 0x00, 0x02]);
    if observation.pdu != expected_pdu {
        return Err(format!(
            "handler PDU {:?} included bytes outside the protocol data unit",
            observation.pdu
        )
        .into());
    }
    let reply = native_adapter_world.last_reply()?;
    if reply.get(..2) != Some([0, 1].as_slice()) {
        return Err("the reply did not echo the transaction identifier from the context".into());
    }
    Ok(())
}
