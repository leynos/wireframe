//! Check ordinary-build exports from `wireframe_testing`.
//! This fixture keeps its test-support API under compile-time coverage and
//! checks that the fixed-header fixtures and their deprecated aliases are
//! reachable from both public paths.

#![expect(
    deprecated,
    reason = "the export check intentionally imports the deprecated fixture aliases"
)]

pub use wireframe_testing::client_pair;
pub use wireframe_testing::runtime_ownership_benchmarks;
pub use wireframe_testing::wait_for_listener_release;
pub use wireframe_testing::{
    WireframePair,
    spawn_wireframe_pair,
    spawn_wireframe_pair_default,
};

use wireframe_testing::helpers::{
    MaxFrameLength as HelperMaxFrameLength,
    PayloadLength as HelperPayloadLength,
    TransactionId as HelperTransactionId,
    correlated_fixed_header_wire as helper_correlated_fixed_header_wire,
    correlated_hotline_wire as helper_correlated_hotline_wire,
    mismatched_total_size_wire as helper_mismatched_total_size_wire,
    oversized_fixed_header_wire as helper_oversized_fixed_header_wire,
    oversized_hotline_wire as helper_oversized_hotline_wire,
    sequential_fixed_header_wire as helper_sequential_fixed_header_wire,
    sequential_hotline_wire as helper_sequential_hotline_wire,
    truncated_fixed_header as helper_truncated_fixed_header,
    truncated_fixed_header_payload as helper_truncated_fixed_header_payload,
    truncated_hotline_header as helper_truncated_hotline_header,
    truncated_hotline_payload as helper_truncated_hotline_payload,
    valid_fixed_header_frame as helper_valid_fixed_header_frame,
    valid_fixed_header_wire as helper_valid_fixed_header_wire,
    valid_hotline_frame as helper_valid_hotline_frame,
    valid_hotline_wire as helper_valid_hotline_wire,
};
use wireframe_testing::{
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

fn main() {
    let _ = valid_fixed_header_wire(b"root", 1_u32);
    let _ = valid_fixed_header_wire(b"root", TransactionId(2));
    let _ = helper_valid_fixed_header_wire(b"helper", 3_u32);
    let _ = helper_valid_fixed_header_wire(b"helper", HelperTransactionId(4));

    let _ = valid_fixed_header_frame(b"root", 5_u32);
    let _ = helper_valid_fixed_header_frame(b"helper", HelperTransactionId(6));

    let _ = oversized_fixed_header_wire(8_usize);
    let _ = oversized_fixed_header_wire(MaxFrameLength(9));
    let _ = helper_oversized_fixed_header_wire(10_usize);
    let _ = helper_oversized_fixed_header_wire(HelperMaxFrameLength(11));

    let _ = mismatched_total_size_wire(b"root");
    let _ = helper_mismatched_total_size_wire(b"helper");

    let _ = truncated_fixed_header();
    let _ = helper_truncated_fixed_header();

    let _ = truncated_fixed_header_payload(12_usize);
    let _ = truncated_fixed_header_payload(PayloadLength(13));
    let _ = helper_truncated_fixed_header_payload(14_usize);
    let _ = helper_truncated_fixed_header_payload(HelperPayloadLength(15));

    let _ = correlated_fixed_header_wire(16_u32, &[b"a"]);
    let _ = helper_correlated_fixed_header_wire(HelperTransactionId(17), &[b"b"]);

    let _ = sequential_fixed_header_wire(18_u32, &[b"c", b"d"]);
    let _ = helper_sequential_fixed_header_wire(HelperTransactionId(19), &[b"e"]);

    let _ = valid_hotline_wire(b"root-legacy", 20_u32);
    let _ = helper_valid_hotline_wire(b"helper-legacy", HelperTransactionId(21));
    let _ = valid_hotline_frame(b"root-legacy", 22_u32);
    let _ = helper_valid_hotline_frame(b"helper-legacy", HelperTransactionId(23));
    let _ = oversized_hotline_wire(24_usize);
    let _ = helper_oversized_hotline_wire(HelperMaxFrameLength(25));
    let _ = truncated_hotline_header();
    let _ = helper_truncated_hotline_header();
    let _ = truncated_hotline_payload(26_usize);
    let _ = helper_truncated_hotline_payload(HelperPayloadLength(27));
    let _ = correlated_hotline_wire(28_u32, &[b"f"]);
    let _ = helper_correlated_hotline_wire(HelperTransactionId(29), &[b"g"]);
    let _ = sequential_hotline_wire(30_u32, &[b"h"]);
    let _ = helper_sequential_hotline_wire(HelperTransactionId(31), &[b"i"]);
}