# Zero-copy benchmark baselines

> **Rename note (2026-12-07):** The `hotline_*` rows, and the embedded codec
> segment in identifiers such as `middleware_passthrough_hotline_*`, measured
> the workload now labelled `fixed_header_*` and the codec now named
> `FixedHeaderFrameCodec`. The rows are preserved as measured; only the current
> harness label changed.

This document publishes the measured baselines and accepted criteria with
thresholds for the zero-copy migration in Epic
[#284](https://github.com/leynos/wireframe/issues/284). It is the companion to
the [zero-copy benchmark plan](zero-copy-benchmark-plan.md), which defines the
measurement matrix; this document records what that matrix currently produces.

All sixteen matrix rows now have a harness, and all four measurement kinds —
latency, throughput, allocations, and copied bytes — are reported. The
[threshold review record](#threshold-review-record) settles item `1.2.2` of the
[zero-copy roadmap](zero-copy-frame-and-payload-migration-roadmap.md)
and item `10.2.2` of the
[project roadmap](roadmap.md). [ADR 0030](adrs/adr-0030-removal-criteria-for-the-serializer-materialization.md)
names the serializer materialization the thresholds measure, and the
[threshold register](#threshold-register) ties each threshold to its enforcing
tests or procedure.

## Status

| Measurement kind | Measured today                                                          | Threshold published |
| ---------------- | ----------------------------------------------------------------------- | ------------------- |
| Latency          | All four stages, both codecs, both payload classes                      | Provisional         |
| Throughput       | Same sixteen rows; bytes/s for codec and outbound, messages/s otherwise | Provisional         |
| Allocations      | Codec wrap/decode plus the three pipeline stages                        | Accepted            |
| Copied bytes     | Per-seam byte counts asserted by the test suite, inbound included       | Yes, deterministic  |
| Serializer       | Shared-payload address, allocation, and bytes; both codecs              | Yes, deterministic  |
| Fragmentation    | Paired fragmented and unfragmented wrap                                 | Informational only  |

The rows are stated this way because a reader must not infer coverage from the
presence of a table. "Not measured" and "measured as unchanged" are different
claims, and only the second one can support a release decision.

Two of the four kinds are now enforced rather than reported. Copied bytes are
asserted per seam by `wireframe_testing/tests/copied_bytes.rs`, and buffer
identity and the per-operation allocation bounds are asserted by
`wireframe_testing/tests/pipeline_allocation_invariants`. A regression in
either fails a gate; the timing tables remain captures that a later comparison
interprets. A third gate states the serializer materialization itself: the
shared-payload witness and its allocation control in the same two targets
assert the address, the copied bytes, and the allocation window. None of the
three depends on host load.

Two units appear under throughput and the difference is deliberate. The codec
and outbound stages traverse the payload, so payload bytes per second is a real
rate. Middleware pass-through and request-hook dispatch read a buffer without
traversing it, so their cost does not scale with payload size; reporting bytes
per second there would divide one message by a few nanoseconds and claim
terabytes per second for a 64 KiB frame. Those two groups report messages per
second instead. The [justified exceptions](#justified-exceptions) section
records the other deliberate measurement choices.

## Environment

A baseline is only reproducible alongside the machine and build that produced
it. The capture machine and build are:

| Property  | Value                                                    |
| --------- | -------------------------------------------------------- |
| CPU       | AMD Ryzen 9 3900 12-Core Processor, 24 hardware threads  |
| Memory    | 125 GiB                                                  |
| OS        | Rocky Linux 10.2, kernel 6.12.0-211.62.1.el10_2          |
| Toolchain | `nightly-2026-10-30` from `rust-toolchain.toml`          |
| Compiler  | `rustc 1.101.0-nightly (92b5b8c87 2026-10-29)`           |
| Cargo     | `cargo 1.101.0-nightly (31d3246e0 2026-10-27)`           |
| Profile   | Cargo `release`, the default for `cargo bench`           |
| Features  | `test-support,benchmark-counters`                        |
| Linker    | `make bench-codec` sets `RUSTFLAGS="-D warnings"`, which |
|           | displaces the `mold` flag from `.cargo/config.toml`      |

The toolchain is pinned, so a later run resolves the same `rustc` without a
manual step. The features row is part of the contract, not an incidental flag:
with `benchmark-counters` off the copy recorders compile to empty inline
functions, so a capture taken without it cannot report copied bytes at all. The
linker row is also not incidental — a capture taken through `make` and one
taken through a bare `cargo bench` may differ in link step, and the comparison
rules below require both sides to use the same entry point.

## Measurement provenance

A table below that names a capture uses that one; every other table is from C4.
A comparison across two captures is not evidence about the code, because host
load and harness shape both move between runs.

| Capture | Status     | Revision and tree                                           | Date (UTC) | Host load  | Supplies                                                     |
| ------- | ---------- | ----------------------------------------------------------- | ---------- | ---------- | ------------------------------------------------------------ |
| C1      | Superseded | `9faa56da`                                                  | 2026-10-31 | unrecorded | Encode, decode, fragmentation, allocations                   |
| C2      | Superseded | `0483d86f`, tree `96050eb7`                                 | 2026-11-02 | unrecorded | All rows; serializer timing invalidated by `black_box` scope |
| C3      | Superseded | `0483d86f`, tree `7b9dd482`                                 | 2026-11-02 | below C4   | Corrected harness, uncommitted tree                          |
| C4      | Published  | `bef53308`, tree `8968fd9c716104be90979934f0d24fd77c6a287c` | 2026-11-02 | 18–22      | every table except the outbound encode group                 |
| C5      | Published  | `17b74b3f`, tree `9af3bf3e72f238c4a8053b6bc3dcf991541584c3` | 2026-11-02 | 32–57      | outbound encode timings and outbound allocation times        |

C4 and C5 both used `make bench-codec`, teed to
`/tmp/bench-codec-<branch>.out`, with `RUSTFLAGS="-D warnings"`, the
`test-support,benchmark-counters` features, 100 samples per workload, 3 s
warm-up, and 5 s measurement. Both ran to exit status `0`. Each was taken with
a clean working tree, so `git checkout <revision>` reproduces the measured
sources exactly; the tree object is recorded as well, so a rebase that rewrites
the commit can still be identified against the content that was measured.

C5 exists because the outbound encode harness changed shape after C4: the timer
now starts inside each codec arm, after the codec is constructed, instead of
before the match. C4's outbound timings charge codec construction to the
measured interval, so they are superseded and no longer published. Every other
harness is unchanged between the two revisions, so C4 remains the published
capture for those tables.

C5 was taken at a substantially higher host load than C4 — 32 to 57 against 18
to 22 on 24 hardware threads — because other agents' compile work was running
throughout. Its absolute outbound figures are therefore *not* comparable with
C4's, and no T1 or T2 comparison may be drawn across the two captures. C5
exists to show the shape of the two outbound passes under the new timer, not to
revise an absolute floor.

One source commit between C4 and C5 deduplicated the counter recorders in
`src/benchmark_counters.rs` behind a private `Counter` type. It changes no
harness, payload, feature, or emitted atomic operation: each recorder still
performs one relaxed `fetch_add` at the same seam, and the disabled build's
statics are still zero-sized. A later commit routed that recording through the
two production outbound boundaries described under
[copied bytes](#copied-bytes); it adds one recorder call at a seam C4 already
counted and removes a duplicate one, so it does not change the deterministic
byte totals.

The host was running other agents' compile work throughout both captures. That
is the ordinary state of this machine, not an incident, but it means these are
*relative* baselines: they describe the code as it stands under contention, and
they must be compared against a later capture taken under comparable
contention. Criterion reported between one and thirteen outliers per outbound
workload in C5, which the outlier columns record.

Each figure is a single run. Criterion's confidence interval describes the
uncertainty of the mean within that run; it does not describe the spread
between runs on a loaded host.

Two earlier captures, C2 and C3, are preserved as superseded. The first
reported the serializer-only stage at about 4.6 ns for every payload class,
including 64 KiB, which is not a plausible copy cost. The harness had handed
only the *length* of the serialized buffer to `black_box`, so the optimizer
folded the length to a constant and deleted both the allocation and the fill.
The harness now hands the buffer slice to `black_box`, and the same stage
measures 15.8 ns for 32 bytes and 1.17 µs for 64 KiB. The throughput units for
the two read-only stages changed in the same revision.

The second capture ran the corrected harness, but its sources were an
uncommitted working tree and it was taken at a lower host load. Its
large-payload throughput was 50–53 GiB/s where C4 records 37–44 GiB/s on the
same workloads, a 15–18 % drop that no source change explains. Rather than
carry the earlier floors across a changed capture, the absolute floors in T2
are derived from C4, and this paragraph records the difference so a later
reviewer does not mistake it for a regression.

## Baselines

### Encode

The timed region repeats `wrap_payload` followed by `Encoder::encode` into a
reused write buffer, after `wire.clear()`. Setup happens before the timer
starts. The number is therefore steady-state encode, not allocate-and-encode,
and it covers the transport copy only: the serializer-to-`wrap_payload` seam is
a separate stage measured under [outbound encode](#outbound-encode). It does
not measure the serializer.

| Workload                 | Lower     | Estimate  | Upper     | Throughput   | Outliers |
| ------------------------ | --------- | --------- | --------- | ------------ | -------- |
| `length_delimited_small` | 30.881 ns | 32.575 ns | 34.440 ns | 936.84 MiB/s | 8.00%    |
| `length_delimited_large` | 1.3421 µs | 1.3851 µs | 1.4358 µs | 44.065 GiB/s | 11.00%   |
| `hotline_small`          | 43.951 ns | 47.278 ns | 51.858 ns | 645.49 MiB/s | 5.00%    |
| `hotline_large`          | 1.3461 µs | 1.3854 µs | 1.4309 µs | 44.056 GiB/s | 3.00%    |

### Decode

The timed region copies the frozen wire bytes into a fresh `BytesMut`, decodes,
and drops the buffer. That copy mirrors what the `Framed` reader does in
production, so it belongs in the measurement and must not be subtracted by a
later reader.

| Workload                 | Lower     | Estimate  | Upper     | Throughput   | Outliers |
| ------------------------ | --------- | --------- | --------- | ------------ | -------- |
| `length_delimited_small` | 107.01 ns | 112.56 ns | 118.39 ns | 271.12 MiB/s | 5.00%    |
| `length_delimited_large` | 1.5667 µs | 1.6378 µs | 1.7291 µs | 37.267 GiB/s | 6.00%    |
| `hotline_small`          | 60.531 ns | 62.447 ns | 64.337 ns | 488.70 MiB/s | 4.00%    |
| `hotline_large`          | 1.3026 µs | 1.3797 µs | 1.4788 µs | 44.238 GiB/s | 7.00%    |

### Fragmentation

The fragment cap is fixed at 1024 bytes, so a 32-byte payload produces one
fragment and a 64 KiB payload produces 64. Fragmentation is reported as a pair
rather than an absolute; the ratio in the label comes from a 16-iteration
validation probe at setup, so it is indicative and not the confidence-interval
estimate.

| Workload                         | Lower     | Estimate  | Upper     | Outliers |
| -------------------------------- | --------- | --------- | --------- | -------- |
| `unfragmented/small`             | 12.683 ns | 13.184 ns | 13.765 ns | 6.00%    |
| `fragmented/small_ratio_100.062` | 133.10 ns | 138.09 ns | 143.83 ns | 5.00%    |
| `unfragmented/large`             | 10.954 ns | 11.096 ns | 11.274 ns | 9.00%    |
| `fragmented/large_ratio_151.189` | 12.709 µs | 13.656 µs | 14.889 µs | 4.00%    |

The unfragmented large-payload figure is near the floor of what this harness
can time: `wrap_payload` on an already-built `Bytes` is close to free, so the
row measures per-iteration harness overhead more than wrapping. Do not read the
fragmented/unfragmented ratio as a protocol cost without that caveat: for the
large class the ratio of the *estimates* is about 1,231×, while the label
records 151× from a noisier 16-iteration probe. The ratio moves between
captures because the probe is small and the host is loaded; the paired absolute
figures are the stable reading.

### Codec allocations

The allocation counter is a process-global allocator that counts operations
while a gate is open. It counts allocation calls, not bytes. Labels embed the
totals as `wrap_allocs_<n>` and `decode_allocs_<n>`.

| Label                                                   | Time      | Outliers |
| ------------------------------------------------------- | --------- | -------- |
| `length_delimited_small_wrap_allocs_3_decode_allocs_48` | 121.01 ns | 9.00%    |
| `length_delimited_large_wrap_allocs_3_decode_allocs_48` | 2.5023 µs | 1.00%    |
| `hotline_small_wrap_allocs_3_decode_allocs_32`          | 83.583 ns | 5.00%    |
| `hotline_large_wrap_allocs_3_decode_allocs_32`          | 2.3810 µs | 1.00%    |

Three readings matter and none should be over-stated:

- The decode counts are per `VALIDATION_ITERATIONS` batch of 16, and the batch
  excludes setup, so 48 is exactly 3 allocations per decode iteration for the
  length-delimited codec and 32 is exactly 2 for Hotline. These include the
  wire-buffer copy the helper makes each iteration.
- The wrap counts are *not* per iteration. Three allocations across 16 encode
  iterations is below one per iteration, and the counter's own documentation
  says the window includes harness activity. The honest conclusion is that the
  encode loop adds no allocation the counter can attribute — not that encode is
  proven allocation-free.
- The time column is the sum of one encode and one decode batch
  (`iter_custom` returns `encode.elapsed + decode.elapsed`), so it is not
  comparable with the encode and decode tables above.

The window also never executes `Serializer::serialize`, because this benchmark
drives the codec directly. Sites 1 and 2 of the [copied bytes](#copied-bytes)
section are therefore outside this harness rather than invisible to the
allocator.

### Middleware pass-through

The chain is built from the library's `Transform` and `Service` traits and
terminated by a service that returns the request frame unchanged. The frame is
recycled between iterations, so the timed region is chain traversal rather than
allocation. Both timed access modes run the same chain; the mutating policy
rewrites one frame byte before continuing.

A third access mode, `copying`, exists as a seeded fault. It replaces the frame
with a freshly built vector, so it is never timed: its purpose is to prove that
the pointer-identity and allocation checks would notice a copy if one appeared.
`wireframe_testing/tests/pipeline_allocation_invariants` drives it, and
`a_copying_middleware_relocates_the_frame_buffer` and
`copying_middleware_pass_exceeds_payload` fail if the detection stops working.

Throughput is reported as messages per second because the stage borrows the
frame without traversing it.

| Workload                                                 | Lower     | Estimate  | Upper     | Throughput     | Outliers |
| -------------------------------------------------------- | --------- | --------- | --------- | -------------- | -------- |
| `middleware_passthrough_length_delimited_small_readonly` | 54.486 ns | 58.601 ns | 63.316 ns | 17.064 Melem/s | 7.00%    |
| `middleware_passthrough_length_delimited_small_mutating` | 48.660 ns | 50.452 ns | 52.412 ns | 19.821 Melem/s | 11.00%   |
| `middleware_passthrough_length_delimited_large_readonly` | 45.665 ns | 47.129 ns | 49.106 ns | 21.218 Melem/s | 6.00%    |
| `middleware_passthrough_length_delimited_large_mutating` | 47.442 ns | 48.597 ns | 49.766 ns | 20.577 Melem/s | 9.00%    |
| `middleware_passthrough_hotline_small_readonly`          | 49.331 ns | 50.769 ns | 52.305 ns | 19.697 Melem/s | 1.00%    |
| `middleware_passthrough_hotline_small_mutating`          | 50.515 ns | 51.957 ns | 53.572 ns | 19.247 Melem/s | 4.00%    |
| `middleware_passthrough_hotline_large_readonly`          | 47.682 ns | 48.428 ns | 49.249 ns | 20.649 Melem/s | 7.00%    |
| `middleware_passthrough_hotline_large_mutating`          | 50.528 ns | 52.707 ns | 55.242 ns | 18.973 Melem/s | 9.00%    |

The constant cost across payload classes is the expected result: a pass-through
that hands out a shared payload does not touch its bytes. The mutating rows are
the same order of magnitude because a one-byte rewrite is still one write.

### Request-hook dispatch

Dispatch runs through the client's own before-send loop rather than a harness
replica, so the harness and the production path cannot drift apart without
changing the client. The hook is registered once and the buffer built once,
outside the timer.

| Workload                                        | Lower     | Estimate  | Upper     | Throughput     | Outliers |
| ----------------------------------------------- | --------- | --------- | --------- | -------------- | -------- |
| `hook_mutation_length_delimited_small_readonly` | 3.0020 ns | 3.0856 ns | 3.1722 ns | 324.08 Melem/s | 6.00%    |
| `hook_mutation_length_delimited_small_mutating` | 3.0887 ns | 3.2067 ns | 3.3259 ns | 311.85 Melem/s | 12.00%   |
| `hook_mutation_length_delimited_large_readonly` | 3.0293 ns | 3.0997 ns | 3.1785 ns | 322.61 Melem/s | 10.00%   |
| `hook_mutation_length_delimited_large_mutating` | 3.0611 ns | 3.1154 ns | 3.1776 ns | 320.98 Melem/s | 3.00%    |
| `hook_mutation_hotline_small_readonly`          | 2.8211 ns | 2.8684 ns | 2.9251 ns | 348.63 Melem/s | 6.00%    |
| `hook_mutation_hotline_small_mutating`          | 2.8048 ns | 2.8367 ns | 2.8726 ns | 352.52 Melem/s | 6.00%    |
| `hook_mutation_hotline_large_readonly`          | 2.8005 ns | 2.8292 ns | 2.8605 ns | 353.46 Melem/s | 4.00%    |
| `hook_mutation_hotline_large_mutating`          | 2.8624 ns | 2.9173 ns | 2.9774 ns | 342.79 Melem/s | 5.00%    |

Every row is within half a nanosecond of the others, which is what an
O(1)-in-payload dispatch should produce. A regression that made a hook walk the
buffer would appear as a payload-class split here.

### Outbound encode

The stage is the two-step hand-off performed by `encode_message_frame`. The
migration removes the seam between the steps, so they are measured separately:
`outbound_serialize` is `Serializer::serialize` alone and `outbound_encode` is
`serialize` followed by `wrap_payload`.

The harness serializer sizes its output exactly, like `bincode::encode_to_vec`,
so the vector's length equals its capacity. Setup happens before the timer,
each pass constructs its codec before starting that pass's timer, and both
passes hand their resulting buffer slice to `black_box` so the optimizer cannot
delete the fill.

Every figure in this table is from C5, the capture taken after the timer moved
inside each codec arm.

| Workload                                    | Lower     | Estimate  | Upper     | Throughput   | Outliers |
| ------------------------------------------- | --------- | --------- | --------- | ------------ | -------- |
| `outbound_serialize_length_delimited_small` | 16.017 ns | 16.432 ns | 16.866 ns | 1.8137 GiB/s | 2.00%    |
| `outbound_encode_length_delimited_small`    | 22.162 ns | 22.751 ns | 23.348 ns | 1.3100 GiB/s | 5.00%    |
| `outbound_serialize_length_delimited_large` | 1.3727 µs | 1.4280 µs | 1.5103 µs | 42.743 GiB/s | 3.00%    |
| `outbound_encode_length_delimited_large`    | 1.3602 µs | 1.3891 µs | 1.4183 µs | 43.938 GiB/s | 2.00%    |
| `outbound_serialize_hotline_small`          | 19.875 ns | 20.672 ns | 21.474 ns | 1.4417 GiB/s | 1.00%    |
| `outbound_encode_hotline_small`             | 25.700 ns | 27.038 ns | 28.616 ns | 1.1023 GiB/s | 4.00%    |
| `outbound_serialize_hotline_large`          | 1.4578 µs | 1.5041 µs | 1.5513 µs | 40.578 GiB/s | 7.00%    |
| `outbound_encode_hotline_large`             | 1.3173 µs | 1.3468 µs | 1.3832 µs | 45.320 GiB/s | 4.00%    |

`wrap_payload` does not copy the payload — it wraps the existing `Bytes` in the
codec's frame type — so any difference between the two passes is frame
construction and one extra call, not a second 64 KiB traversal. At 32 bytes the
wrapping pass adds 6.3 ns for the default codec and 6.4 ns for Hotline, which
is the frame construction and the extra call. At 64 KiB the wrapping pass is
*lower* than the serializer-only pass in this capture, by 39 ns for the default
codec and 158 ns for Hotline. That ordering is not evidence that wrapping
removes work: the two stages were measured minutes apart on a host whose load
moved between 32 and 57, and a confidence interval describes the mean within
one measurement, not the drift between measurements. In every case the
serializer pass accounts for essentially all of the per-message payload work.

### Pipeline allocations

The pipeline allocation groups use the same counting allocator as the codec
baselines and embed the batch total in the label. The window is
`VALIDATION_ITERATIONS` (16) operations and includes harness plumbing, so the
label total is a budget to hold steady, not a per-operation payload figure.
Timing is the same measurement as the corresponding non-allocation group.

#### Middleware pass-through allocations

| Label                                                              | Time      | Outliers |
| ------------------------------------------------------------------ | --------- | -------- |
| `middleware_passthrough_length_delimited_small_readonly_allocs_35` | 46.417 ns | 1.00%    |
| `middleware_passthrough_length_delimited_small_mutating_allocs_35` | 52.092 ns | 4.00%    |
| `middleware_passthrough_length_delimited_large_readonly_allocs_35` | 48.371 ns | 5.00%    |
| `middleware_passthrough_length_delimited_large_mutating_allocs_35` | 50.211 ns | 1.00%    |
| `middleware_passthrough_hotline_small_readonly_allocs_35`          | 50.401 ns | 2.00%    |
| `middleware_passthrough_hotline_small_mutating_allocs_35`          | 54.617 ns | 7.00%    |
| `middleware_passthrough_hotline_large_readonly_allocs_35`          | 57.728 ns | 2.00%    |
| `middleware_passthrough_hotline_large_mutating_allocs_35`          | 66.080 ns | 1.00%    |

All eight rows record 35 allocations per 16 requests, about two per request.
Those are the boxed futures the `Service` trait's object-safe dispatch
requires, not payload buffers. The count is the same for both access modes and
both payload classes, which is the signature of fixed async plumbing rather
than size-dependent work.

The copied-byte counters do not observe this stage: they instrument the
serializer, the hand-off, frame construction, the encoder, and inbound
deserialization, and middleware traversal is none of those. The claims that a
read-only pass preserves the payload buffer, that a mutating hook rewrites it
in place, and that a copying policy relocates it are enforced separately, by
the pointer-identity assertions in
`wireframe_testing/src/codec_benchmarks/pipeline_middleware.rs` and
`pipeline_hooks.rs` and by the allocator-level checks in
`wireframe_testing/tests/pipeline_allocation_invariants`. In particular,
`read_only_middleware_pass_stays_below_payload` bounds one pass's traffic below
the payload size, and `read_only_middleware_counts_match` shows the allocation
count does not depend on payload class.

#### Request-hook dispatch allocations

| Label                                                    | Time      | Outliers |
| -------------------------------------------------------- | --------- | -------- |
| `hook_mutation_length_delimited_small_readonly_allocs_3` | 2.9736 ns | 8.00%    |
| `hook_mutation_length_delimited_small_mutating_allocs_3` | 3.1731 ns | 3.00%    |
| `hook_mutation_length_delimited_large_readonly_allocs_3` | 2.9233 ns | 8.00%    |
| `hook_mutation_length_delimited_large_mutating_allocs_3` | 2.9800 ns | 9.00%    |
| `hook_mutation_hotline_small_readonly_allocs_3`          | 2.8791 ns | 6.00%    |
| `hook_mutation_hotline_small_mutating_allocs_3`          | 2.8935 ns | 3.00%    |
| `hook_mutation_hotline_large_readonly_allocs_3`          | 3.0601 ns | 4.00%    |
| `hook_mutation_hotline_large_mutating_allocs_3`          | 3.2594 ns | 0%       |

Three allocations across 16 dispatches is below one per operation and is
harness noise around a zero-allocation loop.

#### Outbound encode allocations

Times are from C5, which measures the same harness as the timing table above.
The allocation counts are unchanged: every label still records 18.

| Label                                                 | Time      | Outliers |
| ----------------------------------------------------- | --------- | -------- |
| `outbound_serialize_length_delimited_small_allocs_18` | 21.252 ns | 13.00%   |
| `outbound_encode_length_delimited_small_allocs_18`    | 33.806 ns | 7.00%    |
| `outbound_serialize_length_delimited_large_allocs_18` | 1.5970 µs | 8.00%    |
| `outbound_encode_length_delimited_large_allocs_18`    | 1.6297 µs | 13.00%   |
| `outbound_serialize_hotline_small_allocs_18`          | 24.353 ns | 12.00%   |
| `outbound_encode_hotline_small_allocs_18`             | 38.456 ns | 11.00%   |
| `outbound_serialize_hotline_large_allocs_18`          | 1.9332 µs | 11.00%   |
| `outbound_encode_hotline_large_allocs_18`             | 1.8605 µs | 7.00%    |

Eighteen allocations per 16 operations is one serializer vector per message
plus two harness allocations. The wrapping pass adds none, which agrees with
the copied-byte result below: `wrap_payload` moves the existing `Bytes` rather
than allocating a new payload buffer.

## Copied bytes

Copied bytes are counted at each seam by `src/benchmark_counters.rs`, behind the
`benchmark-counters` feature. The result is deterministic — it does not depend
on host load — and the numbers below come from the assertion in
`wireframe_testing/tests/copied_bytes.rs`, not from a timing run.

| Seam                          | Stage that incurs it       | Bytes per message |
| ----------------------------- | -------------------------- | ----------------- |
| Serializer materialization    | `Serializer::serialize`    | `P`               |
| `Vec<u8>` to `Bytes` hand-off | `bytes_from_vec`           | `0`               |
| Frame construction            | `FrameCodec::wrap_payload` | `0`               |
| Transport framing copy        | `Encoder::encode`          | `P`               |
| Outbound total                | serialize + wrap + encode  | `2P`              |
| Inbound deserialization       | `parse_envelope` decode    | `P`               |

`P` is the payload length, 32 bytes or 64 KiB depending on the class, and the
table holds for both the length-delimited codec and Hotline.

The inbound row is the fourth seam and the only one that runs on the receive
path. `parse_envelope` deserializes the frame's bytes into a fresh envelope, so
the message's payload is copied once on arrival however the outbound path is
later changed. The counter is recorded inside the production `parse_envelope`
(`src/app/inbound_handler/dispatch.rs`) rather than in a harness, so the
measurement moves with the code: `record_deserialized` sits after the
trailing-bytes check, which is why a rejected frame is not counted. Deleting
that call makes `inbound_decode_copies_the_payload_once` fail with a recorded
count of `0` against a payload of `32` or `65,536` bytes.

The hand-off is zero because `bytes` 1.12.1's `From<Vec<u8>>` for `Bytes` never
copies the payload: an exact-capacity vector takes the boxed slice, and a
vector with spare capacity allocates a shared control block that still points
at the vector's buffer. The counter exists as a guard against a later `bytes`
change or a hand-off written some other way. Frame construction is zero by
construction: both codecs store the handed-in `Bytes` in their frame type.

The assertion lives in `wireframe_testing/tests/copied_bytes.rs` rather than in
a report, so a regression fails the build. It covers all four codec and
payload-class workloads and states the encoded outbound total as two payload
copies per message: one serializer materialization and one transport framing
copy. That total stays at `2P` for an encoded message and for the frozen
harness, whose message holds a `Vec`. A shared message falls to `P` after item
`11.1.2`; the [shared-payload witness](#what-the-migration-must-remove) states
that, because neither a Criterion workload nor the frozen harness can.

Allocation counts are not a substitute for this measurement. An allocation
counter cannot see a copy into an already-allocated buffer, which is exactly
what the transport framing copy does, so a DHAT total or an allocation delta
between payload classes is an allocation proxy only and cannot satisfy the
copied-byte gate. The copy-site counters are the sole copied-byte gate.

The codec allocation benchmark does not execute the serializer-to-`Bytes` path,
so its windows do not observe the first two sites at all. That is a harness
boundary, not a limit of the allocator: a bench that ran the serializer would
count its allocation.

## What the migration must remove

[ADR 0030](adrs/adr-0030-removal-criteria-for-the-serializer-materialization.md)
defines the materialization that roadmap item `11.1.2` must remove. It is the
*contract-forced* copy: a payload-sized buffer allocated and filled only because
`Serializer::serialize` must return an owned `Vec<u8>`, even when the message
already holds its encoded bytes in a shareable buffer.

Messages fall into two classes:

- A *shared* message holds its encoded bytes as a `Bytes` value. After item
  `11.1.2`, the frame payload must have the same address, the content must be
  unchanged, no crate-owned site may record serializer bytes, and the seam may
  make no payload-sized allocation.
- An *encoded* message must be written by an encoding serializer such as
  Bincode. It still writes `P` bytes once. That encode is inherent, not a
  materialization, and item `11.1.2` does not remove it.

Per-seam totals after item `11.1.2`:

| Seam                          | Shared message | Encoded message |
| ----------------------------- | -------------- | --------------- |
| Serializer materialization    | `0`            | `P`             |
| `Vec<u8>` to `Bytes` hand-off | `0`            | `0`             |
| Frame construction            | `0`            | `0`             |
| Transport framing copy        | `P`            | `P`             |
| Outbound total                | `P`            | `2P`            |

No Criterion workload can evidence the removal: the timed outbound harness
serializes a `Vec`-holding message, whose copy remains. The removal is
evidenced only by the deterministic shared-payload witness, its allocation
check, and the address control. The Bincode path is bounded instead by a
no-regression guard: at most one payload-sized buffer, an allocation-operation
count independent of payload class, and no extra copied bytes.

## Inversion register

Some assertions in the gate state a pre-migration total on purpose. They are
meant to fail once the roadmap item that removes the copy lands, so a failure
there is the migration's success signal rather than a regression. Every such
assertion is registered below with the item that flips it. The test
`inversion_register_names_real_tests`, in the `inversion_register` module
compiled from `wireframe_testing/tests/copied_bytes/inversion_register.rs`,
fails when an entry names a test that no longer exists, so this list and the
gate cannot drift apart.

<!-- inversion-register:start -->

- `inbound_decode_copies_the_payload_once` in
  `wireframe_testing/tests/copied_bytes.rs` — states the inbound decode copy;
  flips when a later envelope payload migration shares the frame's payload with
  the envelope, not in item `11.1.1`'s outbound packet scope.
- `seams_charge_one_payload_per_message_at_any_size` in
  `wireframe_testing/tests/copied_bytes.rs` — states one payload charge per
  message at both seams for any payload length; its inbound half is unchanged
  by item `11.1.1`'s outbound packet scope and flips with a later envelope
  migration, while its outbound Bincode half stays a guard under threshold `T3`.
- `shared_payload_output_matches_the_switch` in
  `wireframe_testing/tests/copied_bytes/shared_payload.rs` — states the
  contract-forced serializer copy; flips when item `11.1.2` sets
  `SERIALIZER_OUTPUT` to `Shared`.
- `shared_payload_output_matches_the_switch_at_any_length` in
  `wireframe_testing/tests/copied_bytes/shared_payload.rs` — states the same
  contract over every non-empty length; flips with item `11.1.2`.
- `shared_payload_allocation_matches_the_switch` in
  `wireframe_testing/tests/pipeline_allocation_invariants/checks/shared.rs` —
  states the seam's payload allocation; flips with item `11.1.2`.

<!-- inversion-register:end -->

An assertion that is deleted by a migration item rather than inverted is not
registered: `default_serializer_leaves_no_spare_capacity` disappears with the
hand-off it controls when item `11.1.2` lands. Assertions whose totals do not
change are guards, not inversions: the Bincode and frozen-harness outbound
totals stay at `2P` and are named under thresholds `T3` and `T6` in the
[threshold register](#threshold-register).

## Read-only and mutation paths

The migration's claim is that read-only paths stop copying and mutation paths
copy only on demand. A threshold that averages the two together cannot test
that claim, so the paths are kept separate.

| Path kind | Stage                   | Measured?                                                        | Baseline                         |
| --------- | ----------------------- | ---------------------------------------------------------------- | -------------------------------- |
| Read-only | Inbound decode          | Yes                                                              | Decode table above               |
| Read-only | Middleware pass-through | Yes, `readonly` rows and the allocation invariants               | Middleware table above           |
| Mutation  | Middleware mutation     | Yes, `mutating` rows                                             | Middleware table above           |
| Read-only | Request-hook read       | Yes, `readonly` rows and the allocation invariants               | Hook table above                 |
| Mutation  | Request-hook mutation   | Yes, `mutating` rows                                             | Hook table above                 |
| Mixed     | Outbound encode         | Yes, serializer-only and serialize-plus-wrap reported separately | Outbound table above             |
| All       | Copied bytes            | Yes, per seam including inbound                                  | Copied-byte table above          |
| All       | Buffer identity         | Yes, pointer identity plus allocator windows                     | `pipeline_allocation_invariants` |

Inbound decode is read-only in the relevant sense: it hands out a payload
without copying it for a caller, though the harness pays the reader's
wire-buffer copy. The outbound stage is mixed by nature — it always writes —
which is why its two passes are separate rows rather than an access-mode split.

## Acceptance thresholds

Payton accepted the following criteria on 2026-12-23 for all sixteen rows.
Apply T3–T7 as written. Use the existing captures as rough timing references.
Until calibration, the T1 failure rule and T2 tripwires flag investigations
only. Neither a timing flag nor an inconclusive run blocks a release. Record
uncertainty explicitly and keep the comparison procedure reproducible.

### Comparison protocol

- Both sides run through the same entry point on the same machine with the same
  features. The baseline side is this revision with this document's capture.
- The comparison is interleaved. Build the baseline and candidate bench
  executables once, then run them back to back in three or more rounds. In each
  round every workload runs the prebuilt baseline (A) and then the candidate
  (B), sharing one `CRITERION_HOME`; the first round saves the named baseline
  and later rounds compare against it.
- `T1` is stated on Criterion's **median** time change. Throughput is derived:
  a median time increase of `est` basis points lowers throughput by
  `10000·est / (10000 + est)` basis points. So +10 % time is −9.09 %
  throughput, and −10 % throughput needs +11.1 % time.
- The per-workload noise term is `N_w = max(1 %, |A₁ − A₂|)`, where `A₁` and
  `A₂` are the baseline runs from adjacent rounds. The 1 % floor matches
  Criterion 0.8.2's default `noise_threshold`.
- A workload is inconclusive, not failed, only when `|A₁ − A₂| ≥ 5 %`, half of
  the 10 % regression limit. Report an inconclusive workload and schedule a
  re-run. Never present an inconclusive result as a pass.
- Record `/proc/loadavg` with each round, and `/proc/pressure/cpu` where the
  kernel exposes pressure-stall information (this host does not, so its absence
  is recorded rather than treated as an error). Report the per-workload maximum
  drift with the fraction of workloads at or above 5 %.
- Benchmark identifiers are frozen with any `_allocs_<n>` suffix stripped;
  allocation counts are compared separately under `T3`.
- An identifier that embeds a value measured at start-up cannot be matched
  between runs. The `codec/fragmentation_overhead` group suffixes its
  fragmented identifiers with the ratio measured by its own baseline, so the two
  `fragmented` workloads lie outside the threshold set and are excluded from
  the interleaved drift record; the two `unfragmented` workloads keep stable
  identifiers and remain comparable. Each probe record states the exclusion.
  Giving the fragmented pair a stable identifier is harness maintenance, not a
  threshold change.
- A harness edit that only adapts a signature, leaving the timed region
  unchanged, does not invalidate the comparison. A changed timed region does.
- The verdict numbers are unchanged: `R` = 10 % and the noise floor is 1 %.

```sh
export CRITERION_HOME="$PWD/target/criterion-aa-probe"
RUSTFLAGS="-D warnings" cargo bench --no-run \
  --bench codec_performance --bench pipeline_performance \
  --features test-support,benchmark-counters
```

An A–B comparison pairs each workload: for every identifier, run the *baseline*
executable A and then the *candidate* executable B, so the pair samples one
stretch of host load. Criterion's positional `FILTER` restricts a run to
identifiers that contain a substring, so the loop runs one identifier at a time.

Two Criterion details matter for a correct record. It sanitizes only the group
segment of an identifier when it builds the result path, so
`codec/encode/hotline_small` writes under `codec_encode/hotline_small`. And a
comparison writes `change/estimates.json` into that directory, where an older
run's file can survive, so the candidate run clears it first and then requires
a fresh one.

`target/aa-identifiers.txt` lists one filter identifier per line; the script
maps each to the benchmark target that measures it in each build, and checks
that the list covers all 32 required timing identifiers before running.

```sh
export CRITERION_HOME="$PWD/target/criterion-compare"
BASE_BIN=<baseline build output directory>
CAND_BIN=<candidate build output directory>
mapfile -t IDS <"$PWD/target/aa-identifiers.txt"
# Set equality against the canonical 32 identifiers, not just a count: this
# rejects a duplicate, a missing identifier, or an informational identifier
# substituted for a required one. `required.txt` holds the same 32 lines as the
# matrix map below, in sorted order.
sorted=$(printf '%s\n' "${IDS[@]}" | sort)
required=$(sort "$PWD/target/aa-required.txt")
if [ "$sorted" != "$required" ]; then
  echo "identifier set differs from the required 32:" >&2
  diff <(printf '%s\n' "$required") <(printf '%s\n' "$sorted") >&2
  exit 1
fi

# Resolve the executable that measures `id` inside a build output directory.
exe_for() { find "$1" -type f -executable -name "$2-*" | head -1; }

for round in a1 a2 a3; do
  out="/tmp/change-$round"; rm -rf "$out"; mkdir -p "$out"
  { printf '%s loadavg: ' "$round"; cat /proc/loadavg
    cat /proc/pressure/cpu 2>/dev/null || echo 'pressure/cpu: unavailable'
  } >>"/tmp/load-$round.out"
  for id in "${IDS[@]}"; do
    kind=${id%%/*}                         # codec or pipeline
    dir="${id%%/*}_${id#*/}"               # Criterion's group sanitisation
    a_exe=$(exe_for "$BASE_BIN" "${kind}_performance")
    b_exe=$(exe_for "$CAND_BIN" "${kind}_performance")
    [ -x "$a_exe" ] && [ -x "$b_exe" ] || { echo "no executable for $id" >&2; exit 1; }
    # A: baseline build. Clear the named baseline first so a successful exit
    # that wrote nothing cannot let B compare against an older baseline.
    rm -rf "$CRITERION_HOME/$dir/round-$round"
    "$a_exe" --bench --save-baseline "round-$round" "$id" || exit 1
    test -d "$CRITERION_HOME/$dir/round-$round" \
      || { echo "baseline not written for $id" >&2; exit 1; }
    # B: candidate build, after removing any previous comparison.
    rm -f "$CRITERION_HOME/$dir/change/estimates.json"
    "$b_exe" --bench --baseline-lenient "round-$round" "$id"
    src="$CRITERION_HOME/$dir/change/estimates.json"
    test -f "$src" || { echo "no fresh comparison for $id" >&2; exit 1; }
    cp "$src" "$out/${dir//\//__}.json"
  done
done
```

`BASE_BIN` and `CAND_BIN` are the output directories from each build's
`cargo bench --no-run`; the script picks the `codec_performance` or
`pipeline_performance` executable that measures the identifier from each. That
is what makes this A–B: different executables on the two sides. The A–A probe
above is the special case where both directories are the same build.
`--baseline-lenient` appears only because the two ratio-suffixed fragmented
identifiers are excluded; the freshness check is stricter than Criterion's own
lenient behaviour for the 32 required identifiers.

Per-workload analysis reads the retained `change/estimates.json` files:

- The per-workload change is Criterion's median `point_estimate` for the
  candidate relative to that round's baseline.
- Adjacent baseline drift `|A₁ − A₂|` is the baseline side's own median change
  recorded in the next round's baseline, or, when only one baseline exists, the
  difference between the same workload's baseline medians across rounds. Report
  the drift next to the change so `N_w` is auditable.
- Normalize every identifier by stripping `_allocs_<n>`. After normalization the
  compared set must equal the threshold set below, with an exclusion recorded
  only for the two ratio-suffixed `fragmented` workloads above. A workload
  present in one side and absent from the other is a comparison failure, not a
  silent skip. `--baseline-lenient` is used only because the two excluded
  fragmented identifiers cannot match; every other identifier must appear.

The sixteen threshold matrix rows map to these Criterion identifiers. The codec
executable contributes the eight `codec/{encode,decode}/*` rows and the
pipeline executable the twenty-four `pipeline/{hooks,middleware,outbound}/*`
rows; each matrix row below names one representative identifier per measured
class.

| Matrix row               | Identifiers (per codec and payload class)               |
| ------------------------ | ------------------------------------------------------- |
| Encode (4)               | `codec/encode/{length_delimited,hotline}_{small,large}` |
| Decode (4)               | `codec/decode/{length_delimited,hotline}_{small,large}` |
| Middleware (4 read-only) | `pipeline/middleware/middleware_passthrough_*_readonly` |
| Middleware (4 mutating)  | `pipeline/middleware/middleware_passthrough_*_mutating` |
| Hooks (4 read-only)      | `pipeline/hooks/hook_mutation_*_readonly`               |
| Hooks (4 mutating)       | `pipeline/hooks/hook_mutation_*_mutating`               |
| Outbound serialize (4)   | `pipeline/outbound/outbound_serialize_*`                |
| Outbound encode (4)      | `pipeline/outbound/outbound_encode_*`                   |

The two excluded ratio-suffixed `fragmented` identifiers and the two
`unfragmented` informational identifiers are outside the sixteen threshold
rows; the unfragmented pair is recorded in the A–A probe as informational.

Find the executables from the `Executable ... (path)` lines Cargo prints after
`cargo bench --no-run`; this workspace emits them under
`target/release/build/wireframe/<hash>/out/` rather than `target/release/deps/`.

- Compare only like units. A stage measured in messages per second is compared
  against the same stage, never against a bytes-per-second row.

### A–A probe record (2026-12-13)

The probe ran the same prebuilt executables for three rounds back to back: `a1`
saved the named baseline and `a2` and `a3` compared against it with
`--baseline-lenient a1`. Round-start load averages were 28.16, 22.60, and 29.93
on 24 hardware threads; `/proc/pressure/cpu` is unavailable on this kernel.
Thirty-four workloads compared: 4 encode, 4 decode, 2 unfragmented
fragmentation, and 24 pipeline. The two ratio-suffixed fragmented workloads
were excluded under the identifier rule above.

| Round pair   | Median absolute change | Workloads at or above 5 % | Maximum |
| ------------ | ---------------------: | ------------------------: | ------: |
| `a2` vs `a1` | 3.1 %                  | 10 of 34                  | 44.0 %  |
| `a3` vs `a1` | 38.7 %                 | 24 of 34                  | 161.5 % |

The 161.5 % maximum is a confirmation-round value on a workload whose
first-pair change was +3.2 %; it is host instability, not a candidate
regression, which is why the `Max` column below exists alongside `N_w`.

All 34 compared workloads follow, ordered by each workload's maximum absolute
drift. `a2` and `a3` are each relative to the `a1` baseline. `a3/a2` is `a3`
re-expressed against `a2` as `((1 + a3) / (1 + a2) − 1)`; subtracting the two
percentages is wrong because they share a denominator. `N_w` is the first-pair
noise term `max(1 %, |a2|)`. `Max` is the largest of `|a2|`, `|a3|`, and
`|a3/a2|`. Every round is the same code, so a large value is host instability,
not a candidate effect.

| Workload                                                                     | `a2` vs `a1` | `a3` vs `a1` | `a3` vs `a2` | `N_w`  | Max     |
| ---------------------------------------------------------------------------- | -----------: | -----------: | -----------: | -----: | ------: |
| `pipeline_middleware/middleware_passthrough_length_delimited_small_readonly` | +3.2 %       | +161.5 %     | +153.4 %     | 3.2 %  | 161.5 % |
| `codec_fragmentation_overhead/unfragmented/small`                            | -0.8 %       | +157.6 %     | +159.6 %     | 1.0 %  | 159.6 % |
| `pipeline_hooks/hook_mutation_length_delimited_small_mutating`               | +1.4 %       | +139.4 %     | +136.1 %     | 1.4 %  | 139.4 % |
| `codec_fragmentation_overhead/unfragmented/large`                            | -9.5 %       | +113.8 %     | +136.3 %     | 9.5 %  | 136.3 % |
| `pipeline_middleware/middleware_passthrough_length_delimited_small_mutating` | -0.2 %       | +111.4 %     | +111.8 %     | 1.0 %  | 111.8 % |
| `pipeline_hooks/hook_mutation_length_delimited_large_mutating`               | +5.4 %       | +87.9 %      | +78.3 %      | 5.4 %  | 87.9 %  |
| `pipeline_middleware/middleware_passthrough_length_delimited_large_readonly` | -2.1 %       | +78.3 %      | +82.2 %      | 2.1 %  | 82.2 %  |
| `pipeline_middleware/middleware_passthrough_length_delimited_large_mutating` | -6.5 %       | +64.4 %      | +75.9 %      | 6.5 %  | 75.9 %  |
| `pipeline_middleware/middleware_passthrough_hotline_small_readonly`          | -5.1 %       | +59.8 %      | +68.4 %      | 5.1 %  | 68.4 %  |
| `pipeline_hooks/hook_mutation_hotline_small_mutating`                        | -7.8 %       | +54.3 %      | +67.4 %      | 7.8 %  | 67.4 %  |
| `codec_decode/hotline_large`                                                 | -2.0 %       | +61.8 %      | +65.1 %      | 2.0 %  | 65.1 %  |
| `pipeline_middleware/middleware_passthrough_hotline_small_mutating`          | -2.5 %       | +60.9 %      | +65.0 %      | 2.5 %  | 65.0 %  |
| `pipeline_middleware/middleware_passthrough_hotline_large_mutating`          | -9.4 %       | +48.5 %      | +63.9 %      | 9.4 %  | 63.9 %  |
| `pipeline_hooks/hook_mutation_hotline_small_readonly`                        | -3.0 %       | +50.2 %      | +54.8 %      | 3.0 %  | 54.8 %  |
| `pipeline_hooks/hook_mutation_length_delimited_small_readonly`               | +0.2 %       | +53.1 %      | +52.8 %      | 1.0 %  | 53.1 %  |
| `pipeline_outbound/outbound_encode_hotline_large`                            | -4.1 %       | +46.6 %      | +52.9 %      | 4.1 %  | 52.9 %  |
| `pipeline_hooks/hook_mutation_hotline_large_mutating`                        | -44.0 %      | -41.0 %      | +5.4 %       | 44.0 % | 44.0 %  |
| `pipeline_hooks/hook_mutation_length_delimited_large_readonly`               | -0.2 %       | +36.3 %      | +36.6 %      | 1.0 %  | 36.6 %  |
| `pipeline_middleware/middleware_passthrough_hotline_large_readonly`          | -10.6 %      | +4.7 %       | +17.1 %      | 10.6 % | 17.1 %  |
| `codec_decode/hotline_small`                                                 | -3.0 %       | +9.1 %       | +12.4 %      | 3.0 %  | 12.4 %  |
| `codec_decode/length_delimited_large`                                        | +0.8 %       | +12.4 %      | +11.6 %      | 1.0 %  | 12.4 %  |
| `pipeline_outbound/outbound_serialize_length_delimited_small`                | -9.8 %       | -7.0 %       | +3.2 %       | 9.8 %  | 9.8 %   |
| `codec_decode/length_delimited_small`                                        | +4.1 %       | +8.0 %       | +3.7 %       | 4.1 %  | 8.0 %   |
| `pipeline_outbound/outbound_encode_length_delimited_large`                   | +3.1 %       | -3.8 %       | -6.8 %       | 3.1 %  | 6.8 %   |
| `pipeline_outbound/outbound_serialize_hotline_large`                         | -6.0 %       | -6.6 %       | -0.6 %       | 6.0 %  | 6.6 %   |
| `pipeline_outbound/outbound_serialize_hotline_small`                         | -4.7 %       | +1.4 %       | +6.3 %       | 4.7 %  | 6.3 %   |
| `pipeline_outbound/outbound_serialize_length_delimited_large`                | -4.8 %       | -5.4 %       | -0.6 %       | 4.8 %  | 5.4 %   |
| `codec_encode/length_delimited_large`                                        | -3.1 %       | +1.6 %       | +4.9 %       | 3.1 %  | 4.9 %   |
| `codec_encode/hotline_large`                                                 | +2.4 %       | -1.2 %       | -3.5 %       | 2.4 %  | 3.5 %   |
| `pipeline_outbound/outbound_encode_length_delimited_small`                   | -2.9 %       | -3.4 %       | -0.6 %       | 2.9 %  | 3.4 %   |
| `codec_encode/hotline_small`                                                 | +2.1 %       | +3.3 %       | +1.2 %       | 2.1 %  | 3.3 %   |
| `codec_encode/length_delimited_small`                                        | +1.4 %       | -1.2 %       | -2.5 %       | 1.4 %  | 2.5 %   |
| `pipeline_outbound/outbound_encode_hotline_small`                            | +1.3 %       | -0.8 %       | -2.1 %       | 1.3 %  | 2.1 %   |
| `pipeline_hooks/hook_mutation_hotline_large_readonly`                        | -0.9 %       | -1.6 %       | -0.7 %       | 1.0 %  | 1.6 %   |

Across the three comparisons the per-workload maximum is 161.5 %
(`middleware_passthrough_length_delimited_small_readonly`); 27 of 34 workloads
exceed 5 % on at least one comparison, and the median published maximum is 40.3
%. On the first pair (`a2` vs `a1`) the maximum is 44.0 %, the median `N_w` is
3.1 %, and 10 of 34 workloads sit at or above the 5 % floor.

An earlier attempt was discarded. Its `a1` round ran at load 105–171 while `a2`
and `a3` ran at about 19.6; 33 of 34 workloads moved by 5 % or more, with a
maximum of 87.8 %. That pair is exactly the failure the load band exists to
catch.

Conclusion: on a host shared with other agents, a single interleaved pass
cannot certify `T1`'s 10 % limit for most workloads. The inconclusive rule
applies to the workloads above, and a verdict needs a quiet host inside the C4
load band for historical comparisons. The reviewer deferred controlled
calibration to [#1134](https://github.com/leynos/wireframe/issues/1134).

### Throughput and latency regression limits

T1. A workload fails when the median time change is worse than +10 % **and**
the lower confidence bound of that change also exceeds `N_w`, the per-workload
noise term defined in the comparison protocol. The estimate shows the
regression; the lower bound rules out a noise-only artefact. This rule applies
per workload, never to an average: a 10 % loss on the default path is not
offset by a gain elsewhere. It is stated on time only; the throughput
equivalence is derived as in the comparison protocol.

T2. On the named baseline machine only, a large-payload workload must not fall
below these absolute floors, set at 90 % of the C4 estimate and rounded down.
They are a tripwire for a structural change that a relative comparison against
a corrupted baseline could hide; a breach triggers an interleaved re-run and
never fails a release on its own. The floors come from C4, whose host load was
18–22 on 24 hardware threads; a capture taken outside that band is not
comparable with them.

| Workload                        | Floor    |
| ------------------------------- | -------- |
| `length_delimited_large` encode | 39 GiB/s |
| `length_delimited_large` decode | 33 GiB/s |
| `hotline_large` encode          | 39 GiB/s |
| `hotline_large` decode          | 39 GiB/s |

Small-payload floors are deliberately not set. At tens of nanoseconds with 0–11
% outlier rates they would encode noise as policy; T1 covers them.

### Allocation, copy, and sharing limits

T3. No measured workload may increase its allocation count. Test-enforced
checks are the Bincode allocation-operation count's independence from payload
class (`bincode_outbound_allocation_ops_are_class_independent`), the read-only
middleware and hook counts (`read_only_middleware_counts_match` and
`read_only_hook_counts_match`), and the one-payload hand-off
(`production_outbound_allocates_one_payload`). Benchmark-label counts are
procedure: the decode count stays at 3.0 allocations per iteration for the
length-delimited codec and 2.0 for Hotline; the codec encode window stays at 3
allocations per 16-iteration batch; middleware pass-through stays at 35 per
batch; hook dispatch at 3; and each outbound pass at 18. Identifiers are
compared with the `_allocs_<n>` suffix stripped.

T4. For a serializer that returns a shared buffer, the post-migration seam must
show all of the following: the frame payload has the same address as the
message's buffer, the content is unchanged, no crate-owned site records
serializer bytes, and the seam makes no payload-sized allocation. The evidence
is the shared-payload witness (`shared_payload_output_matches_the_switch` and
its generated property), the allocation check
(`shared_payload_allocation_matches_the_switch`), the address control
(`direct_wrap_keeps_the_address`), and the roadmap coupling test
(`switch_tracks_roadmap_item_11_1_2`). A timing improvement alone does not
satisfy T4.

T5. A read-only stage must add no payload-buffer allocation and no payload byte
copy per operation. The middleware chain's async plumbing allocates about two
control blocks per request, and that fixed count must not grow with payload
class. A mutation stage may copy one payload buffer per mutating operation and
must not copy on its read-only branch. The enforcing checks live in
`wireframe_testing/tests/pipeline_allocation_invariants`: the byte bound is
`read_only_middleware_pass_stays_below_payload` and
`read_only_hooks_stay_below_payload`, payload independence is
`read_only_middleware_counts_match`, buffer preservation is
`middleware_preserves_buffer` and `hooks_preserve_buffer`, and the mutation and
copying controls are `mutating_hook_changes_buffer`,
`copying_hook_relocates_buffer`, and `copying_middleware_relocates_buffer`.

T6. For a shared message, a post-migration outbound total above one payload
copy per message fails the copied-byte gate: the shared witness falls from `P`
serializer bytes to zero, leaving only the transport copy. The Bincode and
frozen-harness totals stay at `2P`; they are guards, not migration targets. The
encoding serializer still writes `P` bytes once, and ADR 0030 says so.

T7. A stage with no harness has no threshold and is reported as unmeasured. It
is not assumed unchanged. No stage is in that position now. Three outbound
copies are named as justified exceptions rather than measured:

- the serializer seam in `send_response_framed`, until item `11.1.2` moves the
  copied-byte recorder to the buffer-building sites;
- the `tokio-util` length-prefix copies inside the caller-supplied encoder in
  `send_response_framed` and the client sink, which happen in third-party code
  wireframe never calls; and
- the test helpers `src/testkit/fragment_drive.rs`, `src/testkit/support.rs`,
  and `fragmenter.rs`, which are outside the measured workload matrix.

### Threshold register

Every threshold above names its enforcing tests or procedure here. The
`threshold_register_matches_the_prose` test parses this block, derives the
identifier set from the prose, and fails when the two disagree, when a named
test or file is absent, when an allocation-binary check is not registered, or
when a procedure names no heading. A threshold enforced in several files gets
one entry per file.

<!-- threshold-register:start -->

- `T1` `procedure` `Comparison protocol` — interleaved median time change.
- `T2` `procedure` `Throughput and latency regression limits` — tripwire
  floors, re-run on breach.
- `T3` `test`
  `wireframe_testing/tests/pipeline_allocation_invariants/checks/guards.rs`
  `bincode_outbound_allocation_ops_are_class_independent` — Bincode allocation
  operations.
- `T3` `test`
  `wireframe_testing/tests/pipeline_allocation_invariants/checks/stages.rs`
  `read_only_middleware_counts_match` `read_only_hook_counts_match` — read-only
  allocation counts.
- `T3` `test`
  `wireframe_testing/tests/pipeline_allocation_invariants/checks/handoff.rs`
  `production_outbound_allocates_one_payload` — one payload allocation.
- `T3` `procedure` `Pipeline allocations` — benchmark allocation labels.
- `T4` `test` `wireframe_testing/tests/copied_bytes/shared_payload.rs`
  `shared_payload_output_matches_the_switch` `direct_wrap_keeps_the_address` —
  address identity and the control.
- `T4` `test`
  `wireframe_testing/tests/pipeline_allocation_invariants/checks/shared.rs`
  `shared_payload_allocation_matches_the_switch` — allocation window.
- `T4` `test` `wireframe_testing/tests/copied_bytes/roadmap_coupling.rs`
  `switch_tracks_roadmap_item_11_1_2` — roadmap coupling.
- `T5` `test`
  `wireframe_testing/tests/pipeline_allocation_invariants/checks/stages.rs`
  `read_only_middleware_pass_stays_below_payload`
  `read_only_hooks_stay_below_payload` `middleware_preserves_buffer`
  `hooks_preserve_buffer` `mutating_hook_changes_buffer`
  `copying_hook_relocates_buffer` `copying_middleware_relocates_buffer` —
  read-only byte bound, buffer preservation, and mutation controls.
- `T6` `test` `wireframe_testing/tests/copied_bytes/shared_payload.rs`
  `shared_payload_output_matches_the_switch`
  `shared_payload_output_matches_the_switch_at_any_length` — shared serializer
  bytes fall from `P` to zero.
- `T6` `test` `wireframe_testing/tests/copied_bytes.rs`
  `outbound_path_copies_the_payload_twice_per_message`
  `default_serializer_and_handoff_copy_the_payload_once`
  `harness_serializer_copies_the_payload_once_at_each_seam` — encoded and
  frozen-harness guards stay at `2P`.
- `T7` `procedure` `Justified exceptions` — uncounted copies named.

<!-- threshold-register:end -->

### Correctness coupling

No performance result is accepted on its own. The same candidate must keep the
coverage below green, because a benchmark that measures a broken contract is
worse than no benchmark.

| Contract              | Coverage                                                         | Status at capture |
| --------------------- | ---------------------------------------------------------------- | ----------------- |
| Codec payload sharing | `src/codec/tests/mod.rs` pointer-identity assertions             | Present           |
| Mutation semantics    | `tests/middleware.rs`, `tests/middleware_order.rs`               | Present           |
| Correlation           | `tests/correlation_id.rs` and middleware correlation tests       | Present           |
| Fragmentation         | `tests/connection_fragmentation.rs`, `tests/fragment_transport/` | Present           |
| Hook behaviour        | `tests/features/client_request_hooks.feature` and its steps      | Present           |
| Wire output           | `tests/frame_codec.rs`, serializer round-trip tests              | Present           |
| Copied bytes          | `wireframe_testing/tests/copied_bytes.rs` per-seam assertions    | Present           |
| Buffer identity       | `wireframe_testing/tests/pipeline_allocation_invariants`         | Present           |
| Payload pass-through  | `tests/features/zero_copy_baseline.feature` and its steps        | Present           |

"Present" means the suite exists at the measured revision. A release candidate
must re-run every suite under roadmap item `13.2.1`; a threshold check on an
unvalidated candidate is not evidence.

## Threshold review record

Payton (@leynos), performance reviewer, accepted
[ADR 0030](adrs/adr-0030-removal-criteria-for-the-serializer-materialization.md)
Option A on 2026-12-23. All seven dispositions refer to the pre-decision
baseline blob `67ef7676442b8634689de8a1c638cb4265161320` in revision
`1fc7db08f92c0cccf7d4167f2b618cc2af81f7ab`.

- T1 — Provisional. Use +10 % median time, the 1 % floor and 5 % drift
  rule for investigation. The shared-host A–A result remains inconclusive.
- T2 — Provisional. Keep the historic C4 floors as machine-specific hints.
- T3 — Accepted. Preserve allocation counts and the encoded-path guard.
- T4 — Accepted. Prove shared identity, content and absence of materialization.
- T5 — Accepted. Separate read-only and mutation costs.
- T6 — Accepted. Apply `P` and `2P` to the measured shared and encoded
  packet paths respectively. Report native framing separately.
- T7 — Accepted. Identify unmeasured stages and exceptions.

[Follow-up #1134](https://github.com/leynos/wireframe/issues/1134) requires
reproducible Mriya runs before hardening T1 and T2. It is non-blocking. Neither
this approval nor calibration establishes delivery of `11.1.2`.

## Justified exceptions

Every matrix row is measured. The remaining deviations are recorded here rather
than left implicit:

- **Middleware and hook throughput is in messages per second.** Both stages
  borrow a buffer without traversing it, so bytes per second would report an
  impossible rate for large payloads. The time column remains comparable across
  payload classes; only the throughput unit differs.
- **Hook dispatch is O(1) in payload size.** The four rows within half a
  nanosecond of each other is the evidence, not a missing row. A hook that
  walked the buffer would show a payload-class split.
- **The codec encode window's wrap count is below one allocation per
  iteration.** Three allocations across 16 iterations is not proof that
  encoding is allocation-free, only that this counter cannot attribute an
  allocation to the loop.
- **The codec allocation time column is an encode-plus-decode sum.** It is not
  comparable with the separate encode and decode tables.
- **Fragmentation ratios come from a 16-iteration probe** and vary between
  captures. The paired absolute figures are the stable reading.
- **Serializer-only timing needs the buffer to escape.** Handing only the
  length to `black_box` let the optimizer delete the allocation and fill; the
  superseded capture in [measurement provenance](#measurement-provenance)
  records the effect.
- **The buffer-identity checks run without the libtest harness.** The checks in
  `wireframe_testing/tests/pipeline_allocation_invariants` install their own
  counting allocator, and a libtest worker thread occasionally allocates on its
  own — two non-zero windows in a thousand trials at capture time. The target
  is therefore a `harness = false` binary with a single thread, so every byte
  its windows report belongs to the code under test. The idle-window check is
  kept at a thousand trials so a regression to threaded execution is caught
  rather than tolerated. A harness-free binary is invisible to `cargo nextest`
  unless it answers the discovery protocol, so the target lists itself as one
  unit when nextest passes `--list` and runs every check on any other
  invocation.
- **Three outbound copies are uncounted by design.** The serializer seam in
  `send_response_framed` is uncounted until item `11.1.2` moves the recorder to
  the buffer-building sites. The `tokio-util` length-prefix copies in
  `send_response_framed` and the client sink happen inside a caller-supplied or
  third-party encoder that wireframe never calls. The test helpers
  `src/testkit/fragment_drive.rs`, `src/testkit/support.rs`, and
  `fragmenter.rs` are outside the measured workload matrix. Threshold `T7`
  records all three.

## Reproducing

```sh
set -o pipefail
COMMIT=$(git rev-parse HEAD)
printf 'commit=%s\n' "$COMMIT"
cat /proc/loadavg
timeout 3600 make bench-codec 2>&1 | tee \
  "/tmp/bench-codec-$(git branch --show-current).out"
```

The copied-byte and allocation-invariant gates are not part of `bench-codec`,
because neither depends on host load:

```sh
cargo test -p wireframe_testing --all-features --test copied_bytes
cargo test -p wireframe_testing --all-features \
  --test pipeline_allocation_invariants
```

The second command runs a plain binary rather than a libtest harness, so it
prints one line per check and exits non-zero on the first failure.

The commit, tree content, and load average are recorded because the harness and
the host both evolve. A number is comparable only to one taken from the same
harness source under comparable contention; when the harness changes, the
baseline is re-taken rather than reinterpreted.

## Capture registry

The registry of captures, their revisions and trees, and which tables each one
supplies is in [measurement provenance](#measurement-provenance).

## References

- [Zero-copy benchmark plan](zero-copy-benchmark-plan.md)
- [Zero-copy migration guide outline](zero-copy-migration-guide-outline.md)
- [Zero-copy release plan](zero-copy-release-plan.md)
- [Zero-copy frame and payload migration roadmap](zero-copy-frame-and-payload-migration-roadmap.md)
- [Frame and `Vec<u8>` inventory](frame-vec-u8-inventory.md)
- [Runtime-ownership baselines](runtime-ownership-baselines.md), the
  repository's existing baseline-document convention
- [ADR 008: zero-copy public byte container](adrs/adr-0008-zero-copy-public-byte-container.md)
- [ADR 009: `Vec<u8>` migration rollout](adrs/adr-0009-rollout-strategy-for-the-vec-u8-to-zero-copy-migration.md)
- [ADR 010: transport frame boundary](adrs/adr-0010-transport-frame-boundary-for-the-zero-copy-migration.md)
