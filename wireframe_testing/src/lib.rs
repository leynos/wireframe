//! Utilities for driving a [`WireframeApp`](wireframe::app::WireframeApp)
//! with in-memory streams during tests.
//!
//! These helpers spawn the application on a `tokio::io::duplex` stream and
//! return all bytes written by the app for easy assertions. They work with any
//! message implementing `serde::Serialize`. The payload is encoded with
//! [`bincode::encode_to_vec`] using [`bincode::config::standard()`], which means
//! little-endian byte order, variable-length integer encoding and no byte limit
//! are applied. The example uses a simple `u8` value so no generics are
//! required.
//!
//! ```rust
//! use wireframe::app::WireframeApp;
//! use wireframe_testing::drive_with_bincode;
//!
//! # async fn example(app: WireframeApp) {
//! let bytes = drive_with_bincode(app, 42u8).await.unwrap();
//! # }
//! ```

#![forbid(unsafe_code)]
#![recursion_limit = "256"]

// The connection pipeline's future nests deeply enough that the pinned nightly
// used for the dylint gate overflows the default query-depth limit while
// computing the layout of the async test bodies. The compiler recommends a
// higher limit for this crate.

pub mod benchmark_alloc_support;
// Loom removes client/server APIs, so keep network-backed support out too.
#[cfg(not(loom))]
pub mod client_pair;
#[cfg(not(loom))]
mod client_pair_errors;
pub mod codec_benchmarks;
pub mod echo_server;
pub mod helpers;
pub mod integration_helpers;
pub mod logging;
pub mod macros;
pub mod multi_packet;
pub mod observability;
pub mod reassembly;
#[cfg(all(feature = "runtime-benchmarks", not(loom)))]
pub mod runtime_ownership_benchmarks;
#[cfg(not(loom))]
pub mod server_harness;

#[cfg(not(loom))]
pub use client_pair::{WireframePair, spawn_wireframe_pair, spawn_wireframe_pair_default};
pub use echo_server::{ServerMode, process_frame};
#[expect(
    deprecated,
    reason = "re-exporting the deprecated fixture aliases for the migration window"
)]
pub use helpers::{
    MAX_SLOW_IO_CAPACITY,
    MaxFrameLength,
    PayloadLength,
    SlowIoConfig,
    SlowIoPacing,
    TEST_MAX_FRAME,
    TestSerializer,
    TransactionId,
    correlated_fixed_header_wire,
    correlated_hotline_wire,
    decode_frames,
    decode_frames_with_codec,
    decode_frames_with_max,
    drive_prepared_with_frames,
    drive_with_bincode,
    drive_with_codec_frames,
    drive_with_codec_frames_with_capacity,
    drive_with_codec_payloads,
    drive_with_codec_payloads_mut,
    drive_with_codec_payloads_with_capacity,
    drive_with_codec_payloads_with_capacity_mut,
    drive_with_fragment_frames,
    drive_with_fragments,
    drive_with_fragments_mut,
    drive_with_fragments_with_capacity,
    drive_with_frame,
    drive_with_frame_mut,
    drive_with_frame_with_capacity,
    drive_with_frame_with_capacity_mut,
    drive_with_frames,
    drive_with_frames_mut,
    drive_with_frames_with_capacity,
    drive_with_frames_with_capacity_mut,
    drive_with_partial_codec_frames,
    drive_with_partial_fragments,
    drive_with_partial_frames,
    drive_with_partial_frames_mut,
    drive_with_partial_frames_with_capacity,
    drive_with_payloads,
    drive_with_payloads_mut,
    drive_with_slow_codec_frames,
    drive_with_slow_codec_payloads,
    drive_with_slow_frames,
    drive_with_slow_payloads,
    encode_frame,
    encode_payloads_with_codec,
    extract_payloads,
    mismatched_total_size_wire,
    new_test_codec,
    oversized_fixed_header_wire,
    oversized_hotline_wire,
    prepare_and_drive_with_frames,
    run_app,
    run_with_duplex_server,
    sequential_fixed_header_wire,
    sequential_hotline_wire,
    truncated_fixed_header,
    truncated_fixed_header_payload,
    truncated_hotline_header,
    truncated_hotline_payload,
    valid_fixed_header_frame,
    valid_fixed_header_wire,
    valid_hotline_frame,
    valid_hotline_wire,
};
#[cfg(not(loom))]
pub use integration_helpers::wait_for_listener_release;
pub use integration_helpers::{
    CommonHandler,
    CommonTestApp,
    CommonTestEnvelope,
    Echo,
    TestApp,
    TestError,
    TestResult,
    echo_app_factory,
    echo_handler,
    factory,
    unused_listener,
    wait_for_server_readiness,
};
pub use logging::{LoggerHandle, logger};
#[doc(inline)]
pub use multi_packet::collect_multi_packet;
pub use observability::{Labels, ObservabilityHandle, obs_handle};
#[cfg(not(loom))]
pub use server_harness::{
    RunningWireframeServer,
    ServerHarnessOptions,
    ShutdownOutcome,
    spawn_wireframe_server,
    spawn_wireframe_server_and_connect,
    spawn_wireframe_server_on,
    spawn_wireframe_server_with_options,
};

#[cfg(test)]
mod test_attempt;
