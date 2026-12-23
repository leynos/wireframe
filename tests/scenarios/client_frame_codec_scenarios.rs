//! Scenario tests for client codec-selection behaviour.

use rstest_bdd_macros::scenario;
use wireframe_testing::TestError;

use crate::fixtures::client_frame_codec::{ClientFrameCodecWorld, client_frame_codec_world};

#[scenario(
    path = "tests/features/client_frame_codec.feature",
    name = "Client and server share a non-default frame codec"
)]
fn shared_non_default_codec(
    client_frame_codec_world: Result<ClientFrameCodecWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}

#[scenario(
    path = "tests/features/client_frame_codec.feature",
    name = "Streaming sends respect the codec's frame limit"
)]
fn streaming_respects_codec_limit(
    client_frame_codec_world: Result<ClientFrameCodecWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}

#[scenario(
    path = "tests/features/client_frame_codec.feature",
    name = "Streaming send rejects a header that fills the codec's frame limit"
)]
fn streaming_rejects_oversized_header(
    client_frame_codec_world: Result<ClientFrameCodecWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}
