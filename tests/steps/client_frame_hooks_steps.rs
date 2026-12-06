//! Step definitions for the contextual client request-hook scenarios.

use rstest_bdd_macros::{given, then, when};
use wireframe::client::FrameOrigin;

use crate::fixtures::client_request_hooks::{ClientRequestHooksWorld, TestResult};

#[given("a client with a rejecting before-send hook")]
fn given_rejecting_before_send(
    client_request_hooks_world: &mut ClientRequestHooksWorld,
) -> TestResult {
    let runtime = client_request_hooks_world.handle();
    runtime.block_on(client_request_hooks_world.connect_with_rejecting_before_send())
}

#[given("a client with a rejecting after-receive hook")]
fn given_rejecting_after_receive(
    client_request_hooks_world: &mut ClientRequestHooksWorld,
) -> TestResult {
    let runtime = client_request_hooks_world.handle();
    runtime.block_on(client_request_hooks_world.connect_with_rejecting_after_receive())
}

#[given("a client with a streaming origin recorder")]
fn given_stream_origin_recorder(
    client_request_hooks_world: &mut ClientRequestHooksWorld,
) -> TestResult {
    let runtime = client_request_hooks_world.handle();
    runtime.block_on(client_request_hooks_world.connect_with_stream_origin_recorder())
}

#[when("the client sends an envelope expecting a hook rejection")]
fn when_send_expecting_rejection(
    client_request_hooks_world: &mut ClientRequestHooksWorld,
) -> TestResult {
    let runtime = client_request_hooks_world.handle();
    runtime.block_on(client_request_hooks_world.send_envelope_expecting_rejection())
}

#[when("the client sends and receives an envelope expecting a hook rejection")]
fn when_send_and_receive_expecting_rejection(
    client_request_hooks_world: &mut ClientRequestHooksWorld,
) -> TestResult {
    let runtime = client_request_hooks_world.handle();
    runtime.block_on(client_request_hooks_world.send_and_receive_expecting_rejection())
}

#[when("the client streams a five-byte body in two-byte chunks")]
fn when_stream_five_bytes(client_request_hooks_world: &mut ClientRequestHooksWorld) -> TestResult {
    let runtime = client_request_hooks_world.handle();
    runtime.block_on(client_request_hooks_world.stream_five_bytes_in_two_byte_chunks())
}

/// Assert the stored rejection matches the expected origin and recycles.
fn assert_rejection(
    client_request_hooks_world: &ClientRequestHooksWorld,
    expected_origin: FrameOrigin,
) -> TestResult {
    let origin = client_request_hooks_world
        .hook_rejection_origin()
        .ok_or("expected a stored hook rejection")?;
    if origin != expected_origin {
        return Err(format!("expected a {expected_origin} rejection, got {origin}").into());
    }
    let error = client_request_hooks_world
        .hook_rejection
        .as_ref()
        .ok_or("expected a stored hook rejection")?;
    if !error.should_recycle_connection() {
        return Err("every hook rejection must recycle the connection".into());
    }
    Ok(())
}

#[then("the client reports a hook rejection for the outbound request")]
fn then_outbound_rejection(client_request_hooks_world: &mut ClientRequestHooksWorld) -> TestResult {
    assert_rejection(client_request_hooks_world, FrameOrigin::Request)
}

#[then("the client reports a hook rejection for the inbound response")]
fn then_inbound_rejection(client_request_hooks_world: &mut ClientRequestHooksWorld) -> TestResult {
    assert_rejection(client_request_hooks_world, FrameOrigin::Response)
}

#[then("the outbound hook saw stream chunks 0, 1, and 2")]
fn then_stream_chunk_origins(
    client_request_hooks_world: &mut ClientRequestHooksWorld,
) -> TestResult {
    let expected = vec![
        FrameOrigin::StreamChunk { index: 0 },
        FrameOrigin::StreamChunk { index: 1 },
        FrameOrigin::StreamChunk { index: 2 },
    ];
    let actual = client_request_hooks_world.stream_origins();
    if actual != expected {
        return Err(format!("expected chunk origins {expected:?}, got {actual:?}").into());
    }
    Ok(())
}
