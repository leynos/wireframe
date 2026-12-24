//! Scenario tests for the unified codec pipeline.

use rstest_bdd_macros::scenario;

use crate::fixtures::unified_codec::*;

#[scenario(
    path = "tests/features/unified_codec.feature",
    name = "Handler response round-trips through the unified pipeline"
)]
fn handler_response_round_trip(unified_codec_world: UnifiedCodecWorld) {
    let _ = unified_codec_world;
}

#[scenario(
    path = "tests/features/unified_codec.feature",
    name = "Fragmented response passes through the unified pipeline"
)]
fn fragmented_response_pipeline(unified_codec_world: UnifiedCodecWorld) {
    let _ = unified_codec_world;
}

#[scenario(
    path = "tests/features/unified_codec.feature",
    name = "A response at the fragment payload cap passes through unfragmented"
)]
fn response_at_fragment_cap_is_unfragmented(unified_codec_world: UnifiedCodecWorld) {
    let _ = unified_codec_world;
}

#[scenario(
    path = "tests/features/unified_codec.feature",
    name = "A response one byte past the fragment payload cap is fragmented"
)]
fn response_past_fragment_cap_is_fragmented(unified_codec_world: UnifiedCodecWorld) {
    let _ = unified_codec_world;
}

#[scenario(
    path = "tests/features/unified_codec.feature",
    name = "A failing second fragment write stops the response"
)]
fn failing_second_fragment_write(unified_codec_world: UnifiedCodecWorld) {
    let _ = unified_codec_world;
}

#[scenario(
    path = "tests/features/unified_codec.feature",
    name = "Small payload passes through the pipeline unfragmented"
)]
fn small_payload_unfragmented(unified_codec_world: UnifiedCodecWorld) {
    let _ = unified_codec_world;
}

#[scenario(
    path = "tests/features/unified_codec.feature",
    name = "Multiple sequential requests pass through the pipeline"
)]
fn multiple_sequential_requests(unified_codec_world: UnifiedCodecWorld) {
    let _ = unified_codec_world;
}

#[scenario(
    path = "tests/features/unified_codec.feature",
    name = "Disabled fragmentation passes large payloads unchanged"
)]
fn disabled_fragmentation_large_payload(unified_codec_world: UnifiedCodecWorld) {
    let _ = unified_codec_world;
}
