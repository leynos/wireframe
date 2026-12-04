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

/// Fail a step when `actual` differs from `expected`.
fn require_byte(actual: u8, expected: u8, subject: &str) -> TestResult {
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

#[then("the unsolicited sink observed {count:usize} frames")]
fn then_sink_frame_count(
    client_unsolicited_world: &ClientUnsolicitedWorld,
    count: usize,
) -> TestResult {
    let actual = client_unsolicited_world.sink_len();
    if actual == count {
        Ok(())
    } else {
        Err(TestError::Msg(format!(
            "sink observed {actual} frames, expected {count}"
        )))
    }
}

#[then("unsolicited sink frame {index:usize} payload is {payload:u8}")]
fn then_sink_payload(
    client_unsolicited_world: &ClientUnsolicitedWorld,
    index: usize,
    payload: u8,
) -> TestResult {
    require_byte(
        client_unsolicited_world.sink_payload(index)?,
        payload,
        "sink frame",
    )
}

#[then("the routed stream yielded {count:usize} reply frames")]
fn then_stream_frame_count(
    client_unsolicited_world: &ClientUnsolicitedWorld,
    count: usize,
) -> TestResult {
    let actual = client_unsolicited_world.stream_len();
    if actual == count {
        Ok(())
    } else {
        Err(TestError::Msg(format!(
            "stream yielded {actual} frames, expected {count}"
        )))
    }
}

#[then("routed stream frame {index:usize} payload is {payload:u8}")]
fn then_stream_payload(
    client_unsolicited_world: &ClientUnsolicitedWorld,
    index: usize,
    payload: u8,
) -> TestResult {
    require_byte(
        client_unsolicited_world.stream_payload(index)?,
        payload,
        "stream frame",
    )
}

#[then("routed stream frame {index:usize} observed {count:usize} sink frames")]
fn then_sink_count_after_frame(
    client_unsolicited_world: &ClientUnsolicitedWorld,
    index: usize,
    count: usize,
) -> TestResult {
    let actual = client_unsolicited_world.sink_count_after(index)?;
    if actual == count {
        Ok(())
    } else {
        Err(TestError::Msg(format!(
            "sink observed {actual} frames after stream frame {index}, expected {count}"
        )))
    }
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

#[then("the rejected frame payload is {payload:u8}")]
fn then_rejected_payload(
    client_unsolicited_world: &mut ClientUnsolicitedWorld,
    payload: u8,
) -> TestResult {
    require_byte(
        client_unsolicited_world.rejected_payload()?,
        payload,
        "rejected frame",
    )
}
