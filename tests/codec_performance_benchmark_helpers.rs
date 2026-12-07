//! Unit tests for codec benchmark workload and measurement helpers.

#![forbid(unsafe_code)]
// These checks rely on real-time measurement behaviour and are unsuitable for loom.
#![cfg(not(loom))]

use rstest::rstest;
use wireframe_testing::codec_benchmarks::{
    AccessMode,
    AllocationBaseline,
    BenchmarkWorkload,
    CodecUnderTest,
    FRAGMENT_PAYLOAD_CAP_BYTES,
    LARGE_PAYLOAD_BYTES,
    Measurement,
    MeasurementExt as _,
    PayloadClass,
    SMALL_PAYLOAD_BYTES,
    VALIDATION_ITERATIONS,
    allocation_label,
    benchmark_workloads,
    measure_decode,
    measure_encode,
    measure_fragmentation_overhead,
    payload_for_class,
    pipeline_label,
};

#[rstest]
#[case::small(PayloadClass::Small, SMALL_PAYLOAD_BYTES)]
#[case::large(PayloadClass::Large, LARGE_PAYLOAD_BYTES)]
fn payload_for_class_matches_expected_size(#[case] class: PayloadClass, #[case] expected: usize) {
    let payload = payload_for_class(class);
    assert_eq!(
        payload.len(),
        expected,
        "payload.len() should equal expected"
    );
}

#[test]
fn benchmark_workloads_cover_default_and_custom_codecs() {
    let workloads = benchmark_workloads();
    assert_eq!(
        workloads.len(),
        4,
        "matrix should include 2 codecs x 2 payload classes"
    );

    let has_default_small = workloads.contains(&BenchmarkWorkload {
        codec: CodecUnderTest::LengthDelimited,
        payload_class: PayloadClass::Small,
    });
    let has_default_large = workloads.contains(&BenchmarkWorkload {
        codec: CodecUnderTest::LengthDelimited,
        payload_class: PayloadClass::Large,
    });
    let has_fixed_header_small = workloads.contains(&BenchmarkWorkload {
        codec: CodecUnderTest::FixedHeader,
        payload_class: PayloadClass::Small,
    });
    let has_fixed_header_large = workloads.contains(&BenchmarkWorkload {
        codec: CodecUnderTest::FixedHeader,
        payload_class: PayloadClass::Large,
    });

    assert!(has_default_small, "assertion failed: has_default_small");
    assert!(has_default_large, "assertion failed: has_default_large");
    assert!(
        has_fixed_header_small,
        "assertion failed: has_fixed_header_small"
    );
    assert!(
        has_fixed_header_large,
        "assertion failed: has_fixed_header_large"
    );
}

#[rstest]
#[case::default_small(BenchmarkWorkload {
    codec: CodecUnderTest::LengthDelimited,
    payload_class: PayloadClass::Small,
})]
#[case::default_large(BenchmarkWorkload {
    codec: CodecUnderTest::LengthDelimited,
    payload_class: PayloadClass::Large,
})]
#[case::fixed_header_small(BenchmarkWorkload {
    codec: CodecUnderTest::FixedHeader,
    payload_class: PayloadClass::Small,
})]
#[case::fixed_header_large(BenchmarkWorkload {
    codec: CodecUnderTest::FixedHeader,
    payload_class: PayloadClass::Large,
})]
fn encode_measurement_reports_requested_iterations(#[case] workload: BenchmarkWorkload) {
    let measurement =
        measure_encode(workload, VALIDATION_ITERATIONS).expect("encode measurement failed");
    assert_measurement_reports_iterations(measurement);
}

/// Assert one measurement reports the requested iterations and payload.
fn assert_measurement_reports_iterations(measurement: Measurement) {
    assert_eq!(
        measurement.operations, VALIDATION_ITERATIONS,
        "measurement.operations should equal VALIDATION_ITERATIONS"
    );
    assert!(
        measurement.payload_bytes > 0,
        "assertion failed: measurement.payload_bytes > 0"
    );
    assert!(
        measurement.nanos_per_op().is_some(),
        "assertion failed: measurement.nanos_per_op().is_some()"
    );
}

#[rstest]
#[case::default_small(BenchmarkWorkload {
    codec: CodecUnderTest::LengthDelimited,
    payload_class: PayloadClass::Small,
})]
#[case::default_large(BenchmarkWorkload {
    codec: CodecUnderTest::LengthDelimited,
    payload_class: PayloadClass::Large,
})]
#[case::fixed_header_small(BenchmarkWorkload {
    codec: CodecUnderTest::FixedHeader,
    payload_class: PayloadClass::Small,
})]
#[case::fixed_header_large(BenchmarkWorkload {
    codec: CodecUnderTest::FixedHeader,
    payload_class: PayloadClass::Large,
})]
fn decode_measurement_reports_requested_iterations(#[case] workload: BenchmarkWorkload) {
    let measurement =
        measure_decode(workload, VALIDATION_ITERATIONS).expect("decode measurement failed");
    assert_measurement_reports_iterations(measurement);
}

#[test]
fn fragmentation_overhead_reports_fragmented_and_unfragmented_results() {
    let overhead = measure_fragmentation_overhead(
        PayloadClass::Large,
        VALIDATION_ITERATIONS,
        FRAGMENT_PAYLOAD_CAP_BYTES,
    )
    .expect("fragmentation overhead measurement failed");

    assert_eq!(
        overhead.unfragmented.operations, VALIDATION_ITERATIONS,
        "overhead.unfragmented.operations should equal VALIDATION_ITERATIONS"
    );
    assert_eq!(
        overhead.fragmented.operations, VALIDATION_ITERATIONS,
        "overhead.fragmented.operations should equal VALIDATION_ITERATIONS"
    );
    assert!(
        overhead.fragmented.payload_bytes >= overhead.unfragmented.payload_bytes,
        "assertion failed: overhead.fragmented.payload_bytes >= \
         overhead.unfragmented.payload_bytes"
    );
    assert!(
        overhead.nanos_ratio().is_some(),
        "assertion failed: overhead.nanos_ratio().is_some()"
    );
}

#[test]
fn allocation_label_includes_wrap_and_decode_counters() {
    let workload = BenchmarkWorkload {
        codec: CodecUnderTest::LengthDelimited,
        payload_class: PayloadClass::Small,
    };
    let label = allocation_label(
        workload,
        AllocationBaseline {
            wrap_allocations: 11,
            decode_allocations: 7,
        },
    );

    assert!(
        label.contains("wrap_allocs_11"),
        "assertion failed: label.contains(\"wrap_allocs_11\")"
    );
    assert!(
        label.contains("decode_allocs_7"),
        "assertion failed: label.contains(\"decode_allocs_7\")"
    );
}

/// The four matrix rows keep their exact identifiers after the rename.
#[test]
fn workload_labels_are_stable_after_the_fixed_header_rename() {
    let labels: Vec<String> = benchmark_workloads()
        .iter()
        .copied()
        .map(BenchmarkWorkload::label)
        .collect();

    assert_eq!(
        labels,
        vec![
            "length_delimited_small",
            "length_delimited_large",
            "fixed_header_small",
            "fixed_header_large",
        ]
    );
}

/// One representative pipeline row and allocation row keep their identifiers.
#[test]
fn pipeline_and_allocation_labels_are_stable_after_the_fixed_header_rename() {
    let workload = BenchmarkWorkload {
        codec: CodecUnderTest::FixedHeader,
        payload_class: PayloadClass::Large,
    };

    assert_eq!(
        pipeline_label("middleware_passthrough", workload, AccessMode::ReadOnly),
        "middleware_passthrough_fixed_header_large_readonly"
    );
    assert_eq!(
        allocation_label(
            workload,
            AllocationBaseline {
                wrap_allocations: 3,
                decode_allocations: 32,
            },
        ),
        "fixed_header_large_wrap_allocs_3_decode_allocs_32"
    );
}
