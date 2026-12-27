//! Scenario bindings for the codec-driver boundary feature.
//! Binds each scenario in `tests/features/codec_driver_boundary.feature` to
//! `CodecDriverBoundaryWorld` in `tests/fixtures/codec_driver_boundary/` and
//! the steps in `tests/steps/codec_driver_boundary_steps.rs`.

use rstest_bdd_macros::scenario;
use wireframe_testing::TestError;

use crate::fixtures::codec_driver_boundary::{
    CodecDriverBoundaryWorld,
    codec_driver_boundary_world,
};

#[scenario(
    path = "tests/features/codec_driver_boundary.feature",
    name = "A handler reply is framed once and hooked once"
)]
fn handler_reply_framed_once(
    codec_driver_boundary_world: Result<CodecDriverBoundaryWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}

#[scenario(
    path = "tests/features/codec_driver_boundary.feature",
    name = "A fragmented reply is written contiguously and in order"
)]
fn fragmented_reply_in_order(
    codec_driver_boundary_world: Result<CodecDriverBoundaryWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}

#[scenario(
    path = "tests/features/codec_driver_boundary.feature",
    name = "A protocol-native codec keeps its own header"
)]
fn native_codec_header(
    codec_driver_boundary_world: Result<CodecDriverBoundaryWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}

#[scenario(
    path = "tests/features/codec_driver_boundary.feature",
    name = "A pushed frame is written as given"
)]
fn pushed_frame_written_as_given(
    codec_driver_boundary_world: Result<CodecDriverBoundaryWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}

#[scenario(
    path = "tests/features/codec_driver_boundary.feature",
    name = "A serialization failure writes nothing"
)]
fn serialization_failure_writes_nothing(
    codec_driver_boundary_world: Result<CodecDriverBoundaryWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}

#[scenario(
    path = "tests/features/codec_driver_boundary.feature",
    name = "A write failure stops the fragment batch"
)]
fn write_failure_stops_fragment_batch(
    codec_driver_boundary_world: Result<CodecDriverBoundaryWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}

#[scenario(
    path = "tests/features/codec_driver_boundary.feature",
    name = "Client requests and streamed bodies use the same framing"
)]
fn client_frames_same_framing(
    codec_driver_boundary_world: Result<CodecDriverBoundaryWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}
