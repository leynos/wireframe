//! Scenario tests for client fragmentation and message assembly.

use rstest_bdd_macros::scenario;
use wireframe_testing::TestError;

use crate::fixtures::client_fragmentation_assembly::*;

#[scenario(
    path = "tests/features/client_fragmentation_assembly.feature",
    name = "Client reassembles a fragmented reply"
)]
fn fragmented_reply(
    client_fragmentation_assembly_world: Result<ClientFragmentationAssemblyWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}

#[scenario(
    path = "tests/features/client_fragmentation_assembly.feature",
    name = "Client assembles a protocol multi-frame reply"
)]
fn multi_frame_reply(
    client_fragmentation_assembly_world: Result<ClientFragmentationAssemblyWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}

#[scenario(
    path = "tests/features/client_fragmentation_assembly.feature",
    name = "Client reports an abandoned assembly as a timeout"
)]
fn assembly_timeout(
    client_fragmentation_assembly_world: Result<ClientFragmentationAssemblyWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}

#[scenario(
    path = "tests/features/client_fragmentation_assembly.feature",
    name = "Client generates a header for each streamed chunk"
)]
fn generated_headers(
    client_fragmentation_assembly_world: Result<ClientFragmentationAssemblyWorld, TestError>,
) -> Result<(), TestError> {
    Ok(())
}
