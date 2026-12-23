# RESP line-search baseline

This document records a before-and-after baseline for issue
[#989](https://github.com/leynos/wireframe/issues/989), which replaces the RESP
example's bytewise CRLF scan with a bounded `memchr::memmem::find` search. It
exists so the change is compared against measurement rather than assertion, and
so a later reader can tell what the numbers do and do not cover.

The change is a targeted reuse of a search primitive. It introduces no parser
framework, changes no framing policy, and does not claim that faster searching
alone makes whole-parser work linear.

## Timed boundary

The timed region is one call to `parse_frame(&buf, 1024)` in
`examples/resp_codec_impl/parse.rs`. The input is a prebuilt `BytesMut` that
every iteration reuses:

- **Included:** the CRLF search, the borrowed line slice, UTF-8 validation,
  and the owned `String` construction and drop for the simple-string frame.
- **Excluded:** building or copying the input frame, Criterion's own
  bookkeeping, and any transport read.

The benchmark measures the parser entry point, not the `RespAdapter` decoder.
Incremental decoding still rescans retained input from offset zero on each
call. A faster search does not remove those repeated scans, make trickled
delivery linear, or prove linear whole-parser work.

## Workloads

Both workloads encode a RESP simple string: `+`, the payload bytes, and the
closing CRLF. The byte counts below are the complete encoded frame, so the
reported throughput covers the prefix and delimiter as well as the payload.

| Workload | Payload | Encoded | Description                  |
| -------- | ------- | ------- | ---------------------------- |
| `tiny`   | 2 B     | 5 B     | `+OK\r\n`, a minimal frame   |
| `max`    | 1021 B  | 1024 B  | A frame at the 1024-byte cap |

The `max` frame is exactly the example's whole-frame cap: 1021 body bytes plus
the `+` prefix and the closing CRLF. The line scanner's own cap is 1024 bytes,
so the 1021-byte line is within its bound as well; the scanner tests cover the
line cap separately. The benchmark deliberately measures `parse_frame`, which
is the boundary the line search lives behind.

## Environment

| Property  | Value                                                     |
| --------- | --------------------------------------------------------- |
| CPU       | AMD Ryzen 9 3900 12-Core Processor, 24 hardware threads   |
| Memory    | 125 GiB                                                   |
| OS        | Rocky Linux 10.2, kernel 6.12.0-211.62.1.el10_2           |
| Toolchain | `nightly-2026-12-02` from `rust-toolchain.toml`           |
| Compiler  | `rustc 1.102.0-nightly (852931e6d 2026-12-01)`            |
| Cargo     | `cargo 1.102.0-nightly (39eba940b 2026-11-27)`            |
| Profile   | Cargo `bench`, the default for `cargo bench`              |
| Features  | `examples`                                                |
| Linker    | `RUSTFLAGS="-D warnings"` displaces the `mold` flag from  |
|           | `.cargo/config.toml`; the platform default linker is used |

## Measurement provenance

| Capture  | Revision                                              | Date (UTC) | Host load | Supplies            |
| -------- | ----------------------------------------------------- | ---------- | --------- | ------------------- |
| `before` | tree `e3098236` with the bytewise scanner substituted | 2026-12-04 | 20        | Bytewise scan       |
| `after`  | `e3098236`                                            | 2026-12-04 | 22–19     | `memmem::find` scan |

The benchmark harness in `benches/resp_line_search.rs` is byte-identical
between the two captures. The before capture used the bytewise scanner retained
as the oracle in `line_tests.rs`, substituted for `parse_line` in the tree at
`e3098236`; the after capture used the same tree unchanged. Each capture is one
run of:

```sh
RUSTFLAGS="-D warnings" cargo bench --features examples \
  --bench resp_line_search -- --save-baseline resp-before
```

for the before capture, and the same command with `--baseline resp-before` for
the after capture. Both exited with status `0`.

Host load is the one-minute average across each capture. The two captures ran
back-to-back under comparable load, but other agents' compile work was running
throughout, so the comparison is indicative rather than a controlled
experiment. Each figure is a single run, and Criterion's confidence interval
describes the uncertainty of the mean within that run; it does not describe the
spread between runs.

## Before

| Workload | Estimate  | Confidence interval | Throughput   | Outliers |
| -------- | --------- | ------------------- | ------------ | -------- |
| `tiny`   | 39.633 ns | 37.767–41.663 ns    | 120.31 MiB/s | 4        |
| `max`    | 571.91 ns | 556.48–588.07 ns    | 1.6675 GiB/s | 2        |

The `tiny` capture reported four high-mild outliers. The `max` capture reported
two high-mild outliers.

## After

| Workload | Estimate  | Confidence interval | Throughput   | Change (time) | Outliers |
| -------- | --------- | ------------------- | ------------ | ------------- | -------- |
| `tiny`   | 53.878 ns | 51.750–56.447 ns    | 88.503 MiB/s | +46.521 %     | 7        |
| `max`    | 168.66 ns | 161.67–175.57 ns    | 5.6543 GiB/s | −73.965 %     | 3        |

The change column is Criterion's estimate against the named baseline. Its
confidence intervals are +38.329 % to +57.391 % for `tiny` and −75.061 % to
−72.717 % for `max`, both with p = 0.00. The `tiny` capture reported four
high-mild and three high-severe outliers; the `max` capture reported three
high-mild outliers.

The tiny workload moved from 39.633 ns to 53.878 ns, and Criterion estimated a
+46.521 % change. A five-byte frame pays the search primitive's fixed setup
cost, which the bytewise loop did not. The absolute difference is about 14 ns,
and the frame is still dominated by the parser's other work. The maximum frame
moved from 571.91 ns to 168.66 ns, with a Criterion change estimate of −73.965
%, because the search now stops at the delimiter without a per-byte branch.

## Interpretation and limits

These figures are single-run captures, not thresholds or correctness gates.
They must not be compared across captures as if they were controlled
measurements.

No length semantics changed. The empty-input, absent-delimiter, exact-limit,
over-limit, split-CRLF, malformed-CR, and multiple-frame cases are covered by
the example's tests against the retained bytewise oracle. The decoder tests
assert that incomplete or rejected input stays unconsumed.

The search window is bounded before the search, so the change introduces no
whole-input allocation or buffer copy. It also does not remove the repeated
scans that incremental decoding performs over retained input, make trickled
delivery linear, or establish that the whole parser is linear. The
`RespAdapter` whole-frame cap remains the outer limit for a complete frame.

## Reproduction

The harness lives in `benches/resp_line_search.rs` and is registered with
`required-features = ["examples"]`. Re-run either capture with the commands
under [measurement provenance](#measurement-provenance).
