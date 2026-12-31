# Can Deku implement private Wireframe layouts?

This disposable experiment for [#1120][spike] builds outside the production
workspace. It uses Wireframe at `fb5c80190e07b22769862a19344cfc2a640cd338` as
the control. Neither published crate acquires a new dependency.

## Recommendation

The spike recommended a conditional go for contract review. The maintainer
subsequently requested implementation of the remaining pull requests above
[#1150](https://github.com/leynos/wireframe/pull/1150), with each merged only
after review and checks converge. Proceed with private Deku layouts under the
conditions below. Production evidence and release qualification remain separate
decisions.

1. Require generated admission before any counted allocation. The raw
   two-byte count for 256 absent words caused one 512-byte allocation. Both
   guarded paths allocated zero bytes, distinguishing refusal at 255 words from
   incomplete input at 256. The guard checks every complete word count through
   256 and rejects trailing data. Keep resource refusal terminal.
2. Restrict direct output to layouts with a validated size and no backpatch.
   Qualify variable fields separately. The tested adapter owns vectors for
   field data and register values. Its growable sink bounds logical output, not
   allocator capacity. Charge these representations and the preflight scan
   before treating them as RFC 0007 compliant.
3. Preserve shared bytes through the default client. Its current
   `ClientCodecConfig::wrap_payload` converts to `BytesMut`. A live shared
   owner forces relocation even without hooks. Require a production client
   address witness before claiming Option A.
4. Review the error taxonomy, declaration grammar and source diagnostics.
   The probe exercises a fixed expansion, a bounded custom field and a
   function-pointer handler. General derives, the public extension API and
   native dispatch require separate review. Preserve peer bytes and keep
   Bincode as the measured control until replacement evidence receives review.

## Measurements

[Raw probe output](results.txt) records requested allocation bytes and
operations in a single-threaded debug build. P ranges over 1, 2, 4096 and 65536
bytes. Four and twenty denote the length-delimited and example fixed-header
codecs. The latter is not Hotline.

| Window                                           | Payload writes | Allocations and requested bytes        |
| ------------------------------------------------ | -------------- | -------------------------------------- |
| Borrow and slice before task transfer            | 0              | 0, address preserved                   |
| Shared range through either server wrapper       | 0              | 0, address preserved                   |
| Fresh sequential readings through either wrapper | P              | 1 × P, no reallocation or heap scratch |
| Default client wrapper with shared backing       | P              | 1 × P, address changed                 |
| Length-delimited framing into empty storage      | P              | 1 × max(8, P + 4)                      |
| Fixed-header framing into empty storage          | P              | 1 × (P + 20)                           |

Holding a subrange kept all P + 2 bytes charged until the last drop. A short
output budget refused before allocating. A deliberate copy relocated the data
and requested at least P bytes. The one-byte reading loop records the actual
output length once. The measurement excludes stack-local scalar and bit state,
operating system buffers and subsequent writes.

All four production path controls emitted 68 bytes for 64 input bytes. The
server recorded 64 serialized and 64 framed bytes. The raw response helper
recorded neither. Both clients recorded 64 serialized bytes and omitted the
framing copy. The edited client changed only the intended byte. These are
counter coverage limits under T7. Keep mutation separate from sharing, and
preserve the current 2P production control under T6.

## Reproduce the experiment

Use the repository's `nightly-2026-12-02` toolchain on Linux. Start in
`tools/deku-spike`. The [lockfile](Cargo.lock) pins Deku and deku_derive 0.21.0
(MIT OR Apache-2.0, declared minimum Rust 1.88 for Deku). The adapter enables
`std` and `bits`, with `descriptive-errors` in the default build. The reduced
build omits descriptive errors and Wireframe defaults. It keeps the measurement
counters. The [inventory](inventory.md) explains why that still includes
Bincode.

```sh
cargo fetch --locked
cargo tree --locked --offline -p layout-spike -e normal,build,features
cargo clippy --locked --offline --workspace --all-targets -- -D warnings
cargo test --frozen -p layout-spike --test compile_error
cargo test --locked --offline --workspace
cargo test --frozen -p layout-spike --test compile_error --no-default-features
cargo test --locked --offline --workspace --no-default-features
cargo run --locked --offline -p peer-probe
cargo rustc --locked --offline -p peer-probe --lib -- -Zunpretty=expanded
cargo rustc --locked --offline -p layout-spike --lib -- -Zunpretty=expanded
export CARGO_TARGET_DIR="$HOME/.cache/wireframe/deku-spike-msrv/target"
RUSTFLAGS='' cargo +1.95.0 test --frozen -p layout-spike --test compile_error
RUSTFLAGS='' cargo +1.95.0 test --locked --offline --workspace
unset CARGO_TARGET_DIR
```

Run each focused [trybuild harness](tests/compile_error.rs) first to warm its
nested build with the same features and compiler as the following suite. The
passing fixture dispatches a valid handler. The two rejection fixtures pin the
diagnostics for an unrelated request and a wrong completion type. The consumer
doctests illustrate the same constraints with a renamed dependency.

The stable invocation clears the repository's nightly-only compiler flags.
Trybuild removes `RUSTFLAGS` when launching Cargo from its generated project.
Keep the stable target outside the checkout so that the nested build also
avoids the repository's nightly-only configuration.

The renamed consumer imports Wireframe as `protocol` and the experimental
adapter as `layouts`. A fixed request macro delegates to private derives through
`$crate`. Only the two-word request has a declaration macro here. Its `Option`
return intentionally loses diagnostic detail and its convenience encoder uses a
vector. Neither is the proposed production contract. See the
[external examples](consumer/src/lib.rs) for rejected request and result types.
Private derives alone do not prove downstream derive hygiene.

## What the controls isolate

- [Peer bytes](vectors.md) drive the [Deku adapter](native.md), the
  [alternative backends](alternatives.md) and a small generated reader. All
  consume a selected layout. The generated writer also rebuilds the complete
  frame from typed values and external context. The harness selects the layout
  variant. It does not discover a session phase from the wire. The `binrw`,
  `bin-proto` and `wire-rs` comparisons establish agreement on valid layouts and
  [check rejection](src/alternatives/rejection.rs) of invalid reply markers,
  odd response counts and trailing register bytes. These examples do not
  establish general malformed-input or allocation guarantees.
- [Count admission](src/count.rs) isolates a truncated two-byte count of
  256 words. The direct control can allocate for those words before reading
  one. The guarded version checks cardinality and available input first. Deku's
  special `Vec<u8>` reader uses seek-to-end and restore to check availability.
  That does not enforce a caller's allocation budget.
- [Direct output](src/output.rs) uses a known-size sequence of derived
  one-byte readings. One forward pass writes to the final `BytesMut` and
  freezes it. The sink accepts position queries and rejects backpatching. The
  input is generated, with no payload staging or sizing pass. This case does
  not measure the variable-length field vectors in the adapter.
- [The consumer](consumer/src/main.rs) measures an already-charged subrange
  and a fresh output separately. A `Bytes::from_owner` drop witness holds P + 2
  bytes across an asynchronous task transfer. The window excludes owner
  construction and task scheduling. A copying control must relocate the data.
  This models lifetime only. It does not implement RFC 0007.
- [Current paths](consumer/src/paths.rs) hand 64 pre-encoded bytes to the
  actual server, raw response helper and client over duplex streams. The
  adapter must materialize a vector today. Each peer checks exactly one length
  prefix and the expected payload. The mutation case changes one byte. Raw and
  client counters omit some transport copies. Zero in those columns cannot
  establish absence of copying.

The workspace test command runs the
[allocation witnesses](consumer/tests/allocation.rs) in a fresh process. This
keeps unrelated test harness allocations out of the measurement windows. The
separate run command also prints the raw results. Run both nightly
configurations and the default Rust 1.95.0 configuration above to check the
layouts, consumer and compile-fail examples.

The expanded consumer calls the adapter's `read_body` and `write_body` without
Deku traits or error types in public signatures. The adapter expansion
implements `DekuReader` and `DekuWriter` privately and uses `Limit::new_count`
for the word vector. A struct-wide endian setting propagated an unwanted
context into nested fields. Scoping the setting to the count fixed that
mismatch.

## Reproduce the existing controls

Run from the repository root with its locked dependencies already fetched.

```sh
cargo test --frozen -p wireframe_testing --test copied_bytes --test pipeline_allocation_invariants \
  --features pipeline-benchmarks
make bench-codec
```

The baseline yielded 51 passing copied-byte tests and 23 successful allocation
checks. They exercise the current materialized serializer, hand-off,
middleware, hook and framing controls. The prototype wraps payloads directly.
Only the production serializer seam can qualify 11.1.2 under ADR 0030. Keep the
existing witness switch and T3–T7 in force.

### Provisional timing

[Criterion estimates](timing.csv) give the 64 control workloads' medians and
95% confidence intervals from each new estimates file. The allocation labels
preserve T3's batch counts on both sizes. Wrap used 3 allocations, decode used
48 and 32 per 16 operations, middleware used 35, hooks used 3 and outbound used
18. The read-only, mutating and copying checks exercise T5. The shared server
prototype meets the local T4 observations. The default client fails that
address test and the production switch stays unchanged.

| Large codec      | Encode median (ns) | Decode median (ns) | Encode estimate (GiB/s) | Decode estimate (GiB/s) |
| ---------------- | ------------------ | ------------------ | ----------------------- | ----------------------- |
| Length-delimited | 1245.77            | 1168.56            | 48.081                  | 51.975                  |
| Fixed header     | 1063.24            | 1101.40            | 56.889                  | 54.749                  |

Throughput comes from Criterion's printed estimates, separately from the median
time statistic. The one-minute load average was 8.27 at invocation and 15.01
after the run. Neither observation is inside C4's 18–22 band. This is one
control capture on a shared Linux host. T1 has no paired production change to
compare, and the T2 floors are machine-specific. Both remain inconclusive
pending #1134. No speedup is inferred for Deku.

## Evidence for the deferred writer

The measured boundary ends at the codec buffer. The sole writer can retain that
contiguous buffer and advance an offset on short writes. It cannot recover the
original shared range from a copied buffer. A future segmented path would
retain immutable header, payload and trailer owners plus segment and byte
offsets until settlement. It would need scalar fallback for streams without
vectored writes, a budget for retained capacity and explicit handling of
transformations that require contiguous output. A forward-only sink cannot
patch an unknown length. Such layouts need checked sizing, bounded staging or a
different capability. No partial-write, cancellation, transport or kernel copy
result follows from this experiment. Keep these questions in #1133.

See the [dependency and decision matrix](disposition.md) for issue-by-issue
scope and proposed amendments.

[spike]: https://github.com/leynos/wireframe/issues/1120
