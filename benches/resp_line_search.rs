//! Criterion benchmark for the RESP example's bounded CRLF line search.
//!
//! Two workloads isolate the delimiter scan: `+OK\r\n` and a simple string
//! whose encoded frame is exactly the example codec's 1024-byte limit. The
//! timed region is [`parse_frame`] over a prebuilt [`BytesMut`]. Input
//! construction is outside the measurement, while the owned `String` the
//! parser builds and drops is inside it.
//!
//! The workload sizes include the `+` prefix and the closing CRLF, so the
//! reported throughput describes the complete encoded frame rather than the
//! payload alone.

#![forbid(unsafe_code)]

use std::hint::black_box;

use bytes::{BufMut, BytesMut};
use criterion::{BenchmarkId, Criterion, Throughput};

#[path = "../examples/resp_codec_impl/mod.rs"]
#[expect(
    dead_code,
    reason = "the benchmark exercises only the example's parse path"
)]
mod resp_codec_impl;

use resp_codec_impl::parse::parse_frame;

/// Frame-size policy used by the example: 1024 bytes.
const MAX_FRAME_LENGTH: usize = 1024;

/// Payload of the tiny workload; its encoded frame is `+OK\r\n`.
const TINY_PAYLOAD: &[u8] = b"OK";

/// Payload length of the maximum workload; its encoded frame is 1024 bytes.
const MAX_PAYLOAD_BYTES: usize = MAX_FRAME_LENGTH - 3;

/// One benchmark workload and its prebuilt encoded frame.
struct Workload {
    /// Stable Criterion parameter name.
    label: &'static str,
    /// Encoded bytes reused by every iteration.
    encoded: BytesMut,
}

impl Workload {
    /// Build a simple-string frame from an exact payload.
    fn simple_string(label: &'static str, payload: &[u8]) -> Self {
        let mut encoded = BytesMut::with_capacity(payload.len() + 3);
        encoded.put_u8(b'+');
        encoded.extend_from_slice(payload);
        encoded.extend_from_slice(b"\r\n");
        Self { label, encoded }
    }

    /// Number of encoded bytes in the prepared frame.
    fn encoded_len(&self) -> usize { self.encoded.len() }
}

/// Record parse timings for the tiny and maximum-frame workloads.
fn benchmark_line_search(c: &mut Criterion) {
    let max_payload = vec![b'a'; MAX_PAYLOAD_BYTES];
    let workloads = [
        Workload::simple_string("tiny", TINY_PAYLOAD),
        Workload::simple_string("max", max_payload.as_slice()),
    ];

    let mut group = c.benchmark_group("resp/line_search");
    for workload in &workloads {
        group.throughput(Throughput::Bytes(workload.encoded_len() as u64));
        group.bench_function(BenchmarkId::from_parameter(workload.label), |b| {
            b.iter(|| {
                let encoded = black_box(&workload.encoded);
                black_box(parse_frame(encoded, MAX_FRAME_LENGTH))
            });
        });
    }
    group.finish();
}

/// Entry point for the RESP line-search benchmark.
fn main() {
    let mut criterion = Criterion::default().configure_from_args();
    benchmark_line_search(&mut criterion);
    criterion.final_summary();
}
