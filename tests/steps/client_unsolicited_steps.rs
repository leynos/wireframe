//! Step definitions for routed client behavioural tests.

use rstest_bdd_macros::{given, then, when};
use wireframe::client::UnsolicitedSinkError;

use crate::fixtures::client_unsolicited::{
    ClientUnsolicitedWorld,
    TestError,
    TestResult,
    push,
    reply,
    terminator,
};

/// Fail a step when two byte payloads differ.
fn require_byte(actual: u8, expected: u8, subject: &str) -> TestResult {
    if actual == expected {
        Ok(())
    } else {
        Err(TestError::Msg(format!(
            "{subject} mismatch: expected {expected}, got {actual}"
        )))
    }
}

/// Fail a step when two counts differ.
fn require_count(actual: usize, expected: usize, subject: &str) -> TestResult {
    if actual == expected {
        Ok(())
    } else {
        Err(TestError::Msg(format!(
            "{subject} mismatch: expected {expected}, got {actual}"
        )))
    }
}

#[given("a server that pushes a frame before a correlated reply")]
fn given_push_before_reply(client_unsolicited_world: &mut ClientUnsolicitedWorld) -> TestResult {
    let frames = vec![push(1), reply(9)];
    let runtime = client_unsolicited_world.handle();
    runtime.block_on(client_unsolicited_world.start_server(frames))
}

#[given("a server that pushes a frame between two stream frames")]
fn given_push_between_stream_frames(
    client_unsolicited_world: &mut ClientUnsolicitedWorld,
) -> TestResult {
    let frames = vec![reply(10), push(1), reply(20), terminator()];
    let runtime = client_unsolicited_world.handle();
    runtime.block_on(client_unsolicited_world.start_server(frames))
}

#[given("a server that pushes two frames before the reply")]
fn given_two_pushes_before_reply(
    client_unsolicited_world: &mut ClientUnsolicitedWorld,
) -> TestResult {
    let frames = vec![push(1), push(2), reply(9)];
    let runtime = client_unsolicited_world.handle();
    runtime.block_on(client_unsolicited_world.start_server(frames))
}

#[given("the client's unsolicited sink has capacity {capacity:usize}")]
fn given_sink_capacity(client_unsolicited_world: &mut ClientUnsolicitedWorld, capacity: usize) {
    client_unsolicited_world.set_sink_capacity(capacity);
}

#[given("the client's unsolicited sink is closed")]
fn given_closed_sink(client_unsolicited_world: &mut ClientUnsolicitedWorld) {
    client_unsolicited_world.close_sink();
}

#[when("the client makes a routed correlated call")]
fn when_routed_call(client_unsolicited_world: &mut ClientUnsolicitedWorld) -> TestResult {
    let runtime = client_unsolicited_world.handle();
    runtime.block_on(client_unsolicited_world.routed_call())
}

#[when("the client consumes the routed stream")]
fn when_routed_stream(client_unsolicited_world: &mut ClientUnsolicitedWorld) -> TestResult {
    let runtime = client_unsolicited_world.handle();
    runtime.block_on(client_unsolicited_world.routed_stream())
}

#[then("the routed reply payload is {payload:u8}")]
fn then_reply_payload(
    client_unsolicited_world: &ClientUnsolicitedWorld,
    payload: u8,
) -> TestResult {
    require_byte(
        client_unsolicited_world.reply_payload()?,
        payload,
        "routed reply",
    )
}

#[then("the unsolicited sink contains payload {payload:u8}")]
fn then_sink_contains(
    client_unsolicited_world: &ClientUnsolicitedWorld,
    payload: u8,
) -> TestResult {
    if client_unsolicited_world.sink_contains(payload) {
        Ok(())
    } else {
        Err(TestError::Msg(format!(
            "the unsolicited sink did not contain payload {payload}"
        )))
    }
}

#[then("the routed stream yielded payloads {first:u8} and {second:u8}")]
fn then_stream_payloads(
    client_unsolicited_world: &ClientUnsolicitedWorld,
    first: u8,
    second: u8,
) -> TestResult {
    let expected = vec![first, second];
    let actual = client_unsolicited_world.stream_payloads()?;
    if actual == expected {
        Ok(())
    } else {
        Err(TestError::Msg(format!(
            "stream payloads: expected {expected:?}, got {actual:?}"
        )))
    }
}

#[then("the sink observed {count:usize} frames after reply frame {index:usize}")]
fn then_sink_count_after(
    client_unsolicited_world: &ClientUnsolicitedWorld,
    count: usize,
    index: usize,
) -> TestResult {
    require_count(
        client_unsolicited_world.sink_count_after(index)?,
        count,
        "sink frames after the reply frame",
    )
}

#[then("the routed stream terminated cleanly")]
fn then_stream_terminated(client_unsolicited_world: &ClientUnsolicitedWorld) -> TestResult {
    if client_unsolicited_world.stream_terminated() {
        Ok(())
    } else {
        Err(TestError::Msg(
            "the routed stream did not terminate cleanly".into(),
        ))
    }
}

#[then("the last error is an unsolicited sink full error")]
fn then_full_sink_error(client_unsolicited_world: &ClientUnsolicitedWorld) -> TestResult {
    client_unsolicited_world.require_sink_error(|error| matches!(error, UnsolicitedSinkError::Full))
}

#[then("the last error is an unsolicited sink closed error")]
fn then_closed_sink_error(client_unsolicited_world: &ClientUnsolicitedWorld) -> TestResult {
    client_unsolicited_world
        .require_sink_error(|error| matches!(error, UnsolicitedSinkError::Closed))
}

#[then("the connection requires recycling")]
fn then_connection_recycles(client_unsolicited_world: &ClientUnsolicitedWorld) -> TestResult {
    if client_unsolicited_world
        .last_error()?
        .should_recycle_connection()
    {
        Ok(())
    } else {
        Err(TestError::Msg(
            "the sink failure must mark the connection unsafe for reuse".into(),
        ))
    }
}

#[then("the overflowing call retained payload {payload:u8}")]
fn then_overflow_retained(
    client_unsolicited_world: &mut ClientUnsolicitedWorld,
    payload: u8,
) -> TestResult {
    let retained = client_unsolicited_world.take_rejected_payload()?;
    if retained == payload {
        Ok(())
    } else {
        Err(TestError::Msg(format!(
            "retained payload mismatch: expected {payload}, got {retained}"
        )))
    }
}
