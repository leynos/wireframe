//! Helper utilities for driving `WireframeApp` instances in tests.
//!
//! These functions spin up an application on an in-memory duplex stream and
//! collect the bytes written back by the app for assertions.

use wireframe::{
    app::Envelope,
    frame::FrameMetadata,
    serializer::{MessageCompatibilitySerializer, Serializer},
};

mod codec;
mod codec_drive;
mod codec_ext;
mod codec_fixtures;
mod drive;
mod payloads;
mod runtime;

#[cfg(test)]
mod tests;

/// Serializer bounds expected by the in-memory test harness.
pub trait TestSerializer:
    Serializer
    + MessageCompatibilitySerializer
    + FrameMetadata<Frame = Envelope>
    + Send
    + Sync
    + 'static
{
}

impl<T> TestSerializer for T where
    T: Serializer
        + MessageCompatibilitySerializer
        + FrameMetadata<Frame = Envelope>
        + Send
        + Sync
        + 'static
{
}

/// Default duplex capacity that permits ordinary frame-exchange fixtures.
pub(crate) const DEFAULT_CAPACITY: usize = 4096;
/// Largest capacity accepted by slow-I/O fixtures before they lose their purpose.
pub(crate) const MAX_CAPACITY: usize = wireframe::testkit::MAX_SLOW_IO_CAPACITY;
/// Tiny duplex capacity used to exercise a server with no buffered response room.
pub(crate) const EMPTY_SERVER_CAPACITY: usize = 64;
/// Shared frame cap used by helpers and tests to avoid drift.
pub const TEST_MAX_FRAME: usize = DEFAULT_CAPACITY;

pub use codec::{decode_frames, decode_frames_with_max, encode_frame, new_test_codec};
pub use codec_drive::{
    drive_with_codec_frames,
    drive_with_codec_frames_with_capacity,
    drive_with_codec_payloads,
    drive_with_codec_payloads_mut,
    drive_with_codec_payloads_with_capacity,
    drive_with_codec_payloads_with_capacity_mut,
};
pub use codec_ext::{decode_frames_with_codec, encode_payloads_with_codec, extract_payloads};
#[expect(
    deprecated,
    reason = "re-exporting the deprecated fixture aliases for the migration window"
)]
pub use codec_fixtures::{
    MaxFrameLength,
    PayloadLength,
    TransactionId,
    correlated_fixed_header_wire,
    correlated_hotline_wire,
    mismatched_total_size_wire,
    oversized_fixed_header_wire,
    oversized_hotline_wire,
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
pub use drive::{
    drive_prepared_with_frames,
    drive_with_frame,
    drive_with_frame_mut,
    drive_with_frame_with_capacity,
    drive_with_frame_with_capacity_mut,
    drive_with_frames,
    drive_with_frames_mut,
    drive_with_frames_with_capacity,
    drive_with_frames_with_capacity_mut,
    prepare_and_drive_with_frames,
};
pub use payloads::{drive_with_bincode, drive_with_payloads, drive_with_payloads_mut};
pub use runtime::{run_app, run_with_duplex_server};
pub use wireframe::testkit::{
    MAX_SLOW_IO_CAPACITY,
    SlowIoConfig,
    SlowIoPacing,
    drive_with_fragment_frames,
    drive_with_fragments,
    drive_with_fragments_mut,
    drive_with_fragments_with_capacity,
    drive_with_partial_codec_frames,
    drive_with_partial_fragments,
    drive_with_partial_frames,
    drive_with_partial_frames_mut,
    drive_with_partial_frames_with_capacity,
    drive_with_slow_codec_frames,
    drive_with_slow_codec_payloads,
    drive_with_slow_frames,
    drive_with_slow_payloads,
};
