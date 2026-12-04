//! Step definitions for the unknown-identifier fallback scenarios.
//!
//! Each step drives a [`FallbackWorld`]: `given` steps start an app whose
//! fallback replies, stays silent, or is absent; `when` steps send request
//! envelopes over the in-process transport; and `then` steps assert what the
//! fallback observed, which reply arrived, and whether a warning was logged.

use rstest_bdd_macros::{given, then, when};
use wireframe::{app::Packet, correlation::CorrelatableFrame};

use crate::fixtures::fallback_route::{FallbackMode, FallbackWorld, SeenRequest, TestResult};

/// Correlation identifier every scenario request carries.
const REQUEST_CORRELATION: u64 = 42;

#[given("an app with a fallback route")]
fn given_app_with_fallback(fallback_world: &mut FallbackWorld) -> TestResult {
    fallback_world.start(FallbackMode::Replying)
}

#[given("an app without a fallback route")]
fn given_app_without_fallback(fallback_world: &mut FallbackWorld) -> TestResult {
    fallback_world.start(FallbackMode::None)
}

#[given("an app whose fallback returns an empty response")]
fn given_app_with_empty_fallback(fallback_world: &mut FallbackWorld) -> TestResult {
    fallback_world.start(FallbackMode::Empty)
}

#[when(
    "an unregistered message with identifier {id:u32} and correlation {correlation:u64} arrives"
)]
fn when_unregistered_message(
    fallback_world: &mut FallbackWorld,
    id: u32,
    correlation: u64,
) -> TestResult {
    fallback_world.send_request(id, correlation, b"ping")
}

#[when("a request to the control route identifier {id:u32} arrives")]
fn when_control_route_request(fallback_world: &mut FallbackWorld, id: u32) -> TestResult {
    fallback_world.send_request(id, REQUEST_CORRELATION, b"ping")
}

#[then(
    "the fallback receives identifier {id:u32} and correlation {correlation:u64} with payload \
     {payload:string}"
)]
fn then_fallback_received(
    fallback_world: &mut FallbackWorld,
    id: u32,
    correlation: u64,
    payload: String,
) -> TestResult {
    let seen = fallback_world.seen()?;
    let expected = SeenRequest {
        id,
        correlation_id: Some(correlation),
        payload: payload.into_bytes(),
    };
    if matches!(seen.as_slice(), [only] if *only == expected) {
        Ok(())
    } else {
        Err(format!("the fallback observed {seen:?}, expected [{expected:?}]").into())
    }
}

#[then("the reply carries payload {payload:string} with identifier {id:u32}")]
fn then_reply_carries(fallback_world: &mut FallbackWorld, payload: String, id: u32) -> TestResult {
    let reply = fallback_world.read_reply()?;
    let matches = reply.id() == id
        && reply.correlation_id() == Some(REQUEST_CORRELATION)
        && reply.payload_bytes() == payload.as_bytes();
    if matches {
        Ok(())
    } else {
        Err(format!(
            "the reply carried identifier {}, correlation {:?} and payload {:?}",
            reply.id(),
            reply.correlation_id(),
            reply.payload_bytes()
        )
        .into())
    }
}

#[then("no reply arrives")]
fn then_no_reply(fallback_world: &mut FallbackWorld) -> TestResult {
    fallback_world.expect_no_reply()
}

#[then("a warning is logged for the unregistered identifier")]
fn then_warning_logged(fallback_world: &mut FallbackWorld) -> TestResult {
    fallback_world.expect_unknown_warning()
}

#[then("the fallback connection ends without error")]
fn then_connection_ends(fallback_world: &mut FallbackWorld) -> TestResult {
    fallback_world.close_connection()
}
