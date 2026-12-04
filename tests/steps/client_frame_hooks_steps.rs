//! Step definitions for the contextual client request-hook scenarios.

use rstest_bdd_macros::{given, then, when};
use wireframe::client::FrameOrigin;

use crate::fixtures::client_request_hooks::{ClientRequestHooksWorld, TestResult};

#[given("a client with a rejecting before-send hook")]
fn given_rejecting_before_send(world: &mut ClientRequestHooksWorld) -> TestResult {
    let runtime = world.handle();
    runtime.block_on(world.connect_with_rejecting_before_send())
}

#[given("a client with a rejecting after-receive hook")]
fn given_rejecting_after_receive(world: &mut ClientRequestHooksWorld) -> TestResult {
    let runtime = world.handle();
    runtime.block_on(world.connect_with_rejecting_after_receive())
}

#[given("a client with a streaming origin recorder")]
fn given_stream_origin_recorder(world: &mut ClientRequestHooksWorld) -> TestResult {
    let runtime = world.handle();
    runtime.block_on(world.connect_with_stream_origin_recorder())
}

#[when("the client sends an envelope expecting a hook rejection")]
fn when_send_expecting_rejection(world: &mut ClientRequestHooksWorld) -> TestResult {
    let runtime = world.handle();
    runtime.block_on(world.send_envelope_expecting_rejection())
}

#[when("the client sends and receives an envelope expecting a hook rejection")]
fn when_send_and_receive_expecting_rejection(world: &mut ClientRequestHooksWorld) -> TestResult {
    let runtime = world.handle();
    runtime.block_on(world.send_and_receive_expecting_rejection())
}

#[when("the client streams a five-byte body in two-byte chunks")]
fn when_stream_five_bytes(world: &mut ClientRequestHooksWorld) -> TestResult {
    let runtime = world.handle();
    runtime.block_on(world.stream_five_bytes_in_two_byte_chunks())
}

#[then("the client reports a hook rejection for the outbound request")]
fn then_outbound_rejection(world: &mut ClientRequestHooksWorld) -> TestResult {
    let origin = world
        .hook_rejection_origin()
        .ok_or("expected a stored hook rejection")?;
    if origin != FrameOrigin::Request {
        return Err(format!("expected a request rejection, got {origin}").into());
    }
    let error = world
        .hook_rejection
        .as_ref()
        .ok_or("expected a stored hook rejection")?;
    if error.should_recycle_connection() {
        return Err("a rejected request must leave the connection reusable".into());
    }
    Ok(())
}

#[then("the client reports a hook rejection for the inbound response")]
fn then_inbound_rejection(world: &mut ClientRequestHooksWorld) -> TestResult {
    let origin = world
        .hook_rejection_origin()
        .ok_or("expected a stored hook rejection")?;
    if origin != FrameOrigin::Response {
        return Err(format!("expected a response rejection, got {origin}").into());
    }
    let error = world
        .hook_rejection
        .as_ref()
        .ok_or("expected a stored hook rejection")?;
    if !error.should_recycle_connection() {
        return Err("a consumed inbound frame must recycle the connection".into());
    }
    Ok(())
}

#[then("the outbound hook saw stream chunks 0, 1, and 2")]
fn then_stream_chunk_origins(world: &mut ClientRequestHooksWorld) -> TestResult {
    let expected = vec![
        FrameOrigin::StreamChunk { index: 0 },
        FrameOrigin::StreamChunk { index: 1 },
        FrameOrigin::StreamChunk { index: 2 },
    ];
    let actual = world.stream_origins();
    if actual != expected {
        return Err(format!("expected chunk origins {expected:?}, got {actual:?}").into());
    }
    Ok(())
}
