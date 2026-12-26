//! Step definitions for the codec-driver boundary feature.
//! Implements `tests/features/codec_driver_boundary.feature` against
//! `CodecDriverBoundaryWorld` in `tests/fixtures/codec_driver_boundary/mod.rs`;
//! each synchronous step delegates its async work to the world's runtime.

use rstest_bdd_macros::{given, then, when};

use crate::fixtures::codec_driver_boundary::{CodecDriverBoundaryWorld, TestResult};

#[given("a server using the default codec with a recording before-send hook")]
fn given_default_recording_server(
    codec_driver_boundary_world: &mut CodecDriverBoundaryWorld,
) -> TestResult {
    let runtime = codec_driver_boundary_world.handle();
    runtime.block_on(codec_driver_boundary_world.start_default_recording_server())
}

#[given("a server whose frame budget splits the reply into three fragments")]
fn given_fragmented_server(
    codec_driver_boundary_world: &mut CodecDriverBoundaryWorld,
) -> TestResult {
    let runtime = codec_driver_boundary_world.handle();
    runtime.block_on(codec_driver_boundary_world.start_fragmented_server())
}

#[given("a server using the fixed-header example codec")]
fn given_fixed_header_server(
    codec_driver_boundary_world: &mut CodecDriverBoundaryWorld,
) -> TestResult {
    let runtime = codec_driver_boundary_world.handle();
    runtime.block_on(codec_driver_boundary_world.start_fixed_header_server())
}

#[given("a server that pushes one codec frame during connection setup")]
fn given_push_server(codec_driver_boundary_world: &mut CodecDriverBoundaryWorld) -> TestResult {
    let runtime = codec_driver_boundary_world.handle();
    runtime.block_on(codec_driver_boundary_world.start_push_server())
}

#[given("a server whose serializer rejects the reply")]
fn given_rejecting_serializer_server(
    codec_driver_boundary_world: &mut CodecDriverBoundaryWorld,
) -> TestResult {
    let runtime = codec_driver_boundary_world.handle();
    runtime.block_on(codec_driver_boundary_world.start_rejecting_serializer_server())
}

#[given("a connection over an in-memory stream that fails its second write")]
fn given_failing_stream(codec_driver_boundary_world: &mut CodecDriverBoundaryWorld) -> TestResult {
    let runtime = codec_driver_boundary_world.handle();
    runtime.block_on(codec_driver_boundary_world.prepare_failing_stream_connection())
}

#[given("a client using the default codec against a raw byte peer")]
fn given_raw_byte_peer(codec_driver_boundary_world: &mut CodecDriverBoundaryWorld) -> TestResult {
    let runtime = codec_driver_boundary_world.handle();
    runtime.block_on(codec_driver_boundary_world.start_raw_byte_peer())
}

#[when("a client sends one request and reads one reply frame")]
fn when_request_and_read_reply(
    codec_driver_boundary_world: &mut CodecDriverBoundaryWorld,
) -> TestResult {
    let runtime = codec_driver_boundary_world.handle();
    runtime.block_on(codec_driver_boundary_world.send_request_and_read_reply())
}

#[when("a client sends one request and reads until the final fragment")]
fn when_request_and_read_fragments(
    codec_driver_boundary_world: &mut CodecDriverBoundaryWorld,
) -> TestResult {
    let runtime = codec_driver_boundary_world.handle();
    runtime.block_on(codec_driver_boundary_world.send_request_and_read_fragments())
}

#[when("a client connects and reads one frame")]
fn when_connect_and_read_one_frame(
    codec_driver_boundary_world: &mut CodecDriverBoundaryWorld,
) -> TestResult {
    let runtime = codec_driver_boundary_world.handle();
    runtime.block_on(codec_driver_boundary_world.connect_and_read_one_frame())
}

#[when("a client sends one request and reads until the connection closes")]
fn when_request_and_read_to_close(
    codec_driver_boundary_world: &mut CodecDriverBoundaryWorld,
) -> TestResult {
    let runtime = codec_driver_boundary_world.handle();
    runtime.block_on(codec_driver_boundary_world.send_request_and_read_to_close())
}

#[when("a handler replies with a payload that needs three fragments")]
fn when_failing_stream_reply(
    codec_driver_boundary_world: &mut CodecDriverBoundaryWorld,
) -> TestResult {
    let runtime = codec_driver_boundary_world.handle();
    runtime.block_on(codec_driver_boundary_world.reply_from_failing_stream())
}

#[when("the client sends one request and one two-chunk streaming body")]
fn when_client_request_and_stream(
    codec_driver_boundary_world: &mut CodecDriverBoundaryWorld,
) -> TestResult {
    let runtime = codec_driver_boundary_world.handle();
    runtime.block_on(codec_driver_boundary_world.send_client_request_and_stream())
}

#[then("the reply bytes equal the length prefix followed by the serialized envelope")]
fn then_default_reply_layout(
    codec_driver_boundary_world: &mut CodecDriverBoundaryWorld,
) -> TestResult {
    codec_driver_boundary_world.assert_default_reply_layout()
}

#[then("the hook observed exactly one codec-wrapped frame")]
fn then_hook_observed_one(
    codec_driver_boundary_world: &mut CodecDriverBoundaryWorld,
) -> TestResult {
    codec_driver_boundary_world.assert_hook_observed_one_frame()
}

#[then("the fragment indices are 0, 1 and 2")]
fn then_fragment_indices(codec_driver_boundary_world: &mut CodecDriverBoundaryWorld) -> TestResult {
    codec_driver_boundary_world.assert_fragment_indices()
}

#[then("only the last fragment is marked final")]
fn then_only_last_final(codec_driver_boundary_world: &mut CodecDriverBoundaryWorld) -> TestResult {
    codec_driver_boundary_world.assert_only_last_fragment_final()
}

#[then("the reply bytes equal the fixed header followed by the serialized envelope")]
fn then_fixed_reply_layout(
    codec_driver_boundary_world: &mut CodecDriverBoundaryWorld,
) -> TestResult {
    codec_driver_boundary_world.assert_fixed_header_reply_layout()
}

#[then("the frame bytes equal the pushed frame's encoding")]
fn then_pushed_frame_layout(
    codec_driver_boundary_world: &mut CodecDriverBoundaryWorld,
) -> TestResult {
    codec_driver_boundary_world.assert_pushed_frame_layout()
}

#[then("no reply bytes were received")]
fn then_no_reply_bytes(codec_driver_boundary_world: &mut CodecDriverBoundaryWorld) -> TestResult {
    codec_driver_boundary_world.assert_no_reply_bytes()
}

#[then("the peer received exactly the first fragment frame")]
fn then_first_fragment(codec_driver_boundary_world: &mut CodecDriverBoundaryWorld) -> TestResult {
    codec_driver_boundary_world.assert_first_fragment_received()
}

#[then("the connection ended with a write error")]
fn then_write_error(codec_driver_boundary_world: &mut CodecDriverBoundaryWorld) -> TestResult {
    codec_driver_boundary_world.assert_write_error_reported()
}

#[then("every frame the peer reads equals the expected layout for its payload")]
fn then_client_frames_layout(
    codec_driver_boundary_world: &mut CodecDriverBoundaryWorld,
) -> TestResult {
    codec_driver_boundary_world.assert_client_frames_match_layout()
}

#[then("the codec boundary teardown finishes cleanly")]
fn then_teardown_finishes(
    codec_driver_boundary_world: &mut CodecDriverBoundaryWorld,
) -> TestResult {
    codec_driver_boundary_world.finish()
}
