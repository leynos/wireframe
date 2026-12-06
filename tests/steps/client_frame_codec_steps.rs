//! Step definitions for client codec-selection behavioural tests.
//!
//! All step phrases carry a `frame-codec` marker to avoid collisions with the
//! other client step definitions.

use rstest_bdd_macros::{given, then, when};

use crate::fixtures::client_frame_codec::{ClientFrameCodecWorld, TestResult};

#[given("a frame-codec echo server framing with the MySQL example codec")]
fn given_echo_server(client_frame_codec_world: &mut ClientFrameCodecWorld) -> TestResult {
    client_frame_codec_world.start_echo_server()
}

#[given("a frame-codec peer that records MySQL frames")]
fn given_recording_peer(client_frame_codec_world: &mut ClientFrameCodecWorld) -> TestResult {
    client_frame_codec_world.start_recording_peer()
}

#[given("a frame-codec client framing with a MySQL codec limited to {limit:usize} bytes")]
fn given_client(client_frame_codec_world: &mut ClientFrameCodecWorld, limit: usize) -> TestResult {
    client_frame_codec_world.connect_client(limit)
}

#[when("the frame-codec client sends a request with correlation {correlation_id:u64}")]
fn when_request_sent(
    client_frame_codec_world: &mut ClientFrameCodecWorld,
    correlation_id: u64,
) -> TestResult {
    client_frame_codec_world.call(correlation_id)
}

#[when(
    "the frame-codec client streams a {body_len:usize} byte body behind a {header_len:usize} byte \
     header"
)]
fn when_body_streamed(
    client_frame_codec_world: &mut ClientFrameCodecWorld,
    body_len: usize,
    header_len: usize,
) -> TestResult {
    client_frame_codec_world.stream_body(body_len, header_len)
}

#[then("the frame-codec client receives the echoed reply with correlation {correlation_id:u64}")]
fn then_reply_echoed(
    client_frame_codec_world: &mut ClientFrameCodecWorld,
    correlation_id: u64,
) -> TestResult {
    client_frame_codec_world.assert_echoed_reply(correlation_id)
}

#[then("the frame-codec server handled {expected:usize} request")]
fn then_server_handled(
    client_frame_codec_world: &mut ClientFrameCodecWorld,
    expected: usize,
) -> TestResult {
    client_frame_codec_world.assert_handled(expected)?;
    client_frame_codec_world.shutdown()
}

#[then("no recorded frame-codec payload exceeds {limit:usize} bytes")]
fn then_payloads_within(
    client_frame_codec_world: &mut ClientFrameCodecWorld,
    limit: usize,
) -> TestResult {
    client_frame_codec_world.assert_payloads_within(limit)
}

#[then("the recorded frame-codec payloads carry the {body_len:usize} byte body")]
fn then_body_received(
    client_frame_codec_world: &mut ClientFrameCodecWorld,
    body_len: usize,
) -> TestResult {
    client_frame_codec_world.assert_body_received(body_len)
}

#[then("the frame-codec client reports an invalid streaming request")]
fn then_invalid_request(client_frame_codec_world: &mut ClientFrameCodecWorld) -> TestResult {
    client_frame_codec_world.assert_invalid_request()
}

#[then("no frame-codec payload is recorded")]
fn then_nothing_recorded(client_frame_codec_world: &mut ClientFrameCodecWorld) -> TestResult {
    client_frame_codec_world.assert_nothing_recorded()
}
