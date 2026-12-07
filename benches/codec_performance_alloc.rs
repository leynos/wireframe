//! Criterion benchmarks recording allocation baselines for codec wrapping and decode paths.
//!
//! Allocation counts are captured with a counting global allocator in this bench
//! binary. Baseline counts are embedded in benchmark labels as
//! `wrap_allocs_<n>` and `decode_allocs_<n>`.

#![forbid(unsafe_code)]

use std::hint::black_box;

use bytes::{Bytes, BytesMut};
use criterion::{BenchmarkId, Criterion};
use tokio_util::codec::{Decoder, Encoder};
use wireframe::codec::{
    FrameCodec,
    LengthDelimitedDecoder,
    LengthDelimitedFrameCodec,
    examples::{FixedHeaderAdapter, FixedHeaderFrameCodec},
};
use wireframe_testing::{
    benchmark_alloc_support::{
        INSTRUMENTED_SYSTEM,
        StatsAlloc,
        System,
        count_allocations_or_panic,
        verify_allocation_harness,
    },
    codec_benchmarks::{
        AllocationBaseline,
        BenchmarkWorkload,
        CodecUnderTest,
        LARGE_PAYLOAD_BYTES,
        VALIDATION_ITERATIONS,
        allocation_label,
        benchmark_workloads,
        measure_decode,
        measure_encode,
        payload_for_class,
    },
};

/// Process allocator used by this benchmark so encode/decode baselines cover
/// the same allocation path as the code under test. `stats_alloc` supplies the
/// instrumenting wrapper, so this binary needs no `unsafe` code of its own.
#[global_allocator]
static GLOBAL_ALLOCATOR: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

/// Decoder type used by the length-delimited workload, kept as an alias so the
/// prepared-input enum and its macro-generated constructor share a clear
/// type-level contract.
type LengthDelimitedFrameDecoder = LengthDelimitedDecoder;
/// Decoder type used by the fixed-header workload, paired with the encoded bytes it
/// consumes during each prepared decode iteration.
type FixedHeaderFrameDecoder = FixedHeaderAdapter;

/// Owns encoded input and its stateful decoder so repeated decode measurements
/// reuse the same prepared wire representation without measuring setup work.
enum PreparedDecodeInput {
    /// Prepared length-delimited bytes and decoder state.
    LengthDelimited {
        /// Frozen encoded frame copied into a fresh mutable buffer per decode.
        encoded: Bytes,
        /// Stateful decoder retained across iterations for protocol framing.
        decoder: LengthDelimitedFrameDecoder,
    },
    /// Prepared fixed-header bytes and decoder state.
    FixedHeader {
        /// Frozen encoded fixed-header frame used as the source for each iteration.
        encoded: Bytes,
        /// fixed-header decoder retained across iterations while each buffer is new.
        decoder: FixedHeaderFrameDecoder,
    },
}

/// Generates a constructor that encodes one payload before a benchmark starts;
/// this keeps allocation measurement focused on decoding and preserves the
/// decoder's ownership of protocol state.
macro_rules! codec_prepare_decode_input_fn {
    ($fn_name:ident, $codec_type:ty, $decoder_type:ty, $label_str:literal) => {
        fn $fn_name(payload: Bytes) -> Result<(Bytes, $decoder_type), String> {
            let codec = <$codec_type>::new(LARGE_PAYLOAD_BYTES + 4096);
            let mut seed_encoder = codec.encoder();
            let mut encoded = BytesMut::new();
            seed_encoder
                .encode(codec.wrap_payload(payload), &mut encoded)
                .map_err(|err| format!("{} seed encode failed: {err}", $label_str))?;
            Ok((encoded.freeze(), codec.decoder()))
        }
    };
}

codec_prepare_decode_input_fn!(
    prepare_length_delimited_decode_input,
    LengthDelimitedFrameCodec,
    LengthDelimitedFrameDecoder,
    "length-delimited"
);
codec_prepare_decode_input_fn!(
    prepare_fixed_header_decode_input,
    FixedHeaderFrameCodec,
    FixedHeaderFrameDecoder,
    "fixed_header"
);

/// Builds the codec-specific prepared input and reports seed-encoding failures
/// before timing begins, so setup errors cannot be mistaken for decode results.
fn prepare_decode_input(workload: BenchmarkWorkload) -> Result<PreparedDecodeInput, String> {
    let payload = payload_for_class(workload.payload_class);
    match workload.codec {
        CodecUnderTest::LengthDelimited => prepare_length_delimited_decode_input(payload)
            .map(|(encoded, decoder)| PreparedDecodeInput::LengthDelimited { encoded, decoder }),
        CodecUnderTest::FixedHeader => prepare_fixed_header_decode_input(payload)
            .map(|(encoded, decoder)| PreparedDecodeInput::FixedHeader { encoded, decoder }),
    }
}

/// Supplies the codec-specific naming and payload projection needed to apply
/// one generic decode loop to both frame formats.
struct DecodeOps<D: Decoder> {
    /// Label included in errors so a failed iteration identifies its workload.
    codec_name: &'static str,
    /// Extracts the payload to assert that framing yielded usable data.
    frame_payload: fn(&D::Item) -> &[u8],
}

/// Repeatedly decodes independent copies of one frame and checks that each
/// result has a payload; a fresh buffer prevents consumed bytes from leaking
/// between iterations while the decoder state remains owned by the caller.
fn run_decode_iterations<D>(
    decoder: &mut D,
    encoded: &Bytes,
    iterations: u64,
    decode_ops: &DecodeOps<D>,
) -> Result<(), String>
where
    D: Decoder,
    D::Error: std::fmt::Display,
{
    for _ in 0..iterations {
        let mut wire = BytesMut::from(encoded.as_ref());
        let frame = decoder
            .decode(&mut wire)
            .map_err(|err| format!("{} decode failed: {err}", decode_ops.codec_name))?
            .ok_or_else(|| format!("{} decode produced no frame", decode_ops.codec_name))?;
        if (decode_ops.frame_payload)(&frame).is_empty() {
            return Err(format!(
                "{} decode produced empty payload",
                decode_ops.codec_name
            ));
        }
    }

    Ok(())
}

/// Dispatches prepared input to its matching decoder and payload invariant,
/// preserving the codec-specific state while sharing iteration accounting.
fn run_prepared_decode_iterations(
    prepared_decode_input: &mut PreparedDecodeInput,
    iterations: u64,
) -> Result<(), String> {
    match prepared_decode_input {
        PreparedDecodeInput::LengthDelimited { encoded, decoder } => run_decode_iterations(
            decoder,
            encoded,
            iterations,
            &DecodeOps {
                codec_name: "length-delimited",
                frame_payload: LengthDelimitedFrameCodec::frame_payload,
            },
        ),
        PreparedDecodeInput::FixedHeader { encoded, decoder } => run_decode_iterations(
            decoder,
            encoded,
            iterations,
            &DecodeOps {
                codec_name: "fixed_header",
                frame_payload: FixedHeaderFrameCodec::frame_payload,
            },
        ),
    }
}

/// Registers allocation-baseline labels and timed encode/decode measurements;
/// each workload completes its validation count before Criterion iterations
/// begin, keeping labels stable and making regressions comparable across runs.
fn benchmark_allocations(c: &mut Criterion) {
    let mut group = c.benchmark_group("codec/allocations");

    for workload in benchmark_workloads() {
        let wrap_allocations = count_allocations_or_panic("allocation wrap baseline", || {
            let _ = measure_encode(workload, VALIDATION_ITERATIONS)?;
            Ok(())
        });

        let mut prepared_decode_input = match prepare_decode_input(workload) {
            Ok(prepared_decode_input) => prepared_decode_input,
            Err(err) => panic!("allocation decode baseline setup failed: {err}"),
        };
        let decode_allocations = count_allocations_or_panic("allocation decode baseline", || {
            run_prepared_decode_iterations(&mut prepared_decode_input, VALIDATION_ITERATIONS)
        });

        let label = allocation_label(
            workload,
            AllocationBaseline {
                wrap_allocations,
                decode_allocations,
            },
        );

        group.bench_function(BenchmarkId::from_parameter(label), |b| {
            b.iter_custom(|iters| {
                let encode = match measure_encode(workload, iters) {
                    Ok(value) => value,
                    Err(err) => panic!("allocation encode benchmark failed: {err}"),
                };
                let decode = match measure_decode(workload, iters) {
                    Ok(value) => value,
                    Err(err) => panic!("allocation decode benchmark failed: {err}"),
                };
                black_box(encode.payload_bytes.saturating_add(decode.payload_bytes));
                encode.elapsed + decode.elapsed
            });
        });
    }

    group.finish();
}

/// Entrypoint for codec allocation baseline benchmarks.
///
/// The harness self-check runs first: every label below embeds a count, so a
/// gate that never opened or never closed would make all of them meaningless.
fn main() {
    verify_allocation_harness();
    let mut criterion = Criterion::default().configure_from_args();
    benchmark_allocations(&mut criterion);
    criterion.final_summary();
}
