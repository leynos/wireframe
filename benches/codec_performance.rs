//! Criterion benchmarks for codec throughput, latency, and fragmentation overhead.
//!
//! This benchmark suite covers:
//! - encode and decode throughput/latency for small and large payloads,
//! - default and custom codec paths (`LengthDelimitedFrameCodec`, `FixedHeaderFrameCodec`), and
//! - fragmented versus unfragmented payload-wrapping overhead.

#![forbid(unsafe_code)]

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, Throughput};
use wireframe_testing::codec_benchmarks::{
    FRAGMENT_PAYLOAD_CAP_BYTES,
    Measurement,
    MeasurementExt as _,
    PayloadClass,
    VALIDATION_ITERATIONS,
    benchmark_workloads,
    measure_decode,
    measure_encode,
    measure_fragmentation_overhead,
    measure_fragmented_wrap,
    measure_unfragmented_wrap,
};

/// Measures a fragmented payload using the benchmark suite's fixed fragment
/// capacity.
///
/// Fragment setup is part of the benchmark invariant, so an invalid workload
/// is a configuration error and stops the benchmark instead of recording a
/// misleading timing sample.
fn fragmented_measurement(payload_class: PayloadClass, iterations: u64) -> Measurement {
    match measure_fragmented_wrap(payload_class, iterations, FRAGMENT_PAYLOAD_CAP_BYTES) {
        Ok(measurement) => measurement,
        Err(err) => panic!("fragmented benchmark setup failed: {err}"),
    }
}

/// Records Criterion timings for encoding the representative codec workloads.
///
/// Each custom iteration reports the helper's elapsed duration while
/// black-boxing the encoded byte count keeps the measurement observable to the
/// compiler. Throughput is labelled with the payload size so workload samples
/// remain comparable.
fn benchmark_encode(c: &mut Criterion) {
    let mut group = c.benchmark_group("codec/encode");

    for workload in benchmark_workloads() {
        let bytes = workload.payload_class.len() as u64;
        group.throughput(Throughput::Bytes(bytes));
        group.bench_function(BenchmarkId::from_parameter(workload.label()), |b| {
            b.iter_custom(|iters| match measure_encode(workload, iters) {
                Ok(measurement) => {
                    black_box(measurement.payload_bytes);
                    measurement.elapsed
                }
                Err(err) => panic!("encode benchmark setup failed: {err}"),
            });
        });
    }

    group.finish();
}

/// Records Criterion timings for decoding the representative codec workloads.
///
/// The decode path mirrors the encode measurement contract: elapsed time comes
/// from the shared workload helper, and the decoded byte count is black-boxed
/// to prevent optimization from removing the operation under test.
fn benchmark_decode(c: &mut Criterion) {
    let mut group = c.benchmark_group("codec/decode");

    for workload in benchmark_workloads() {
        let bytes = workload.payload_class.len() as u64;
        group.throughput(Throughput::Bytes(bytes));
        group.bench_function(BenchmarkId::from_parameter(workload.label()), |b| {
            b.iter_custom(|iters| match measure_decode(workload, iters) {
                Ok(measurement) => {
                    black_box(measurement.payload_bytes);
                    measurement.elapsed
                }
                Err(err) => panic!("decode benchmark setup failed: {err}"),
            });
        });
    }

    group.finish();
}

/// Compares wrapped payload costs with and without protocol fragmentation.
///
/// A validated baseline supplies the displayed ratio, then separate Criterion
/// functions measure each wrapping path. Keeping the baseline outside the
/// timed closures avoids folding validation and ratio calculation into the
/// codec timings.
fn benchmark_fragmentation_overhead(c: &mut Criterion) {
    let mut group = c.benchmark_group("codec/fragmentation_overhead");

    for payload_class in [PayloadClass::Small, PayloadClass::Large] {
        let baseline = match measure_fragmentation_overhead(
            payload_class,
            VALIDATION_ITERATIONS,
            FRAGMENT_PAYLOAD_CAP_BYTES,
        ) {
            Ok(result) => result,
            Err(err) => panic!("fragmentation baseline setup failed: {err}"),
        };
        let Some(ratio) = baseline.nanos_ratio() else {
            panic!(
                "fragmentation baseline has no valid nanos_ratio for payload_class={}",
                payload_class.label()
            );
        };
        black_box(baseline.unfragmented.nanos_per_op());
        black_box(baseline.fragmented.nanos_per_op());

        group.bench_function(
            BenchmarkId::new("unfragmented", payload_class.label()),
            |b| {
                b.iter_custom(|iters| {
                    let measurement = measure_unfragmented_wrap(payload_class, iters);
                    black_box(measurement.payload_bytes);
                    measurement.elapsed
                });
            },
        );

        group.bench_function(
            BenchmarkId::new(
                "fragmented",
                format!("{}_ratio_{ratio:.3}", payload_class.label()),
            ),
            |b| {
                b.iter_custom(|iters| {
                    let measurement = fragmented_measurement(payload_class, iters);
                    black_box(measurement.payload_bytes);
                    measurement.elapsed
                });
            },
        );
    }

    group.finish();
}

/// Entrypoint for codec throughput, latency, and fragmentation benchmarks.
fn main() {
    let mut criterion = Criterion::default().configure_from_args();
    benchmark_encode(&mut criterion);
    benchmark_decode(&mut criterion);
    benchmark_fragmentation_overhead(&mut criterion);
    criterion.final_summary();
}
