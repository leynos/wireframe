# Alternative layout crate comparison

This comparison uses the same canonical cases as the private Deku adapter. Each
backend decodes exactly `wire[body_range]` and re-encodes that layout range.
The tests check native envelope bytes and external context separately. The
split Hotline case removes each fragment header, joins the payloads and checks
the result against the canonical parameter body.

## Candidate versions

| Crate                                                 | Version | Licence           | Declared MSRV | Enabled features           |
| ----------------------------------------------------- | ------- | ----------------- | ------------- | -------------------------- |
| [binrw](https://crates.io/crates/binrw/0.15.2)        | 0.15.2  | MIT               | 1.70          | `std`, `verbose-backtrace` |
| [bin-proto](https://crates.io/crates/bin-proto/1.0.0) | 1.0.0   | MIT               | 1.84          | `alloc`, `derive`, `std`   |
| [wire-rs](https://crates.io/crates/wire-rs/0.2.1)     | 0.2.1   | MIT OR Apache-2.0 | none declared | `std`                      |

The repository MSRV is Rust 1.95. `bin-proto` 1.1.0 declares Rust 1.100, so the
comparison pins 1.0.0. `wire-rs` includes `VectoredReader` and `VectoredWriter`
over slices of slices without enabling its optional `ioslice` feature.

## API findings

| Candidate   | Layout and context                                                                                                        | Consumption and output                                                                                       | Main limitation in this comparison                                                                                                                                         |
| ----------- | ------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `binrw`     | Derives `BinRead` and `BinWrite` for structs, including field lengths and counts. Its import arguments can carry context. | A cursor exposes the final stream position for exact-consumption checks. Derived writes can target a cursor. | This harness validates the outer context separately and does not exercise `binrw` import arguments. Variable byte fields decode into owned `Vec` values.                   |
| `bin-proto` | Derives bit-level decode and encode traits, supports length tags and typed context, and can implement custom codecs.      | `decode_all_bytes` checks full input consumption. `encode_bytes_ctx_buf` can write to a caller buffer.       | The comparison uses `encode_bytes_ctx`, which returns a new `Vec`. Variable-length fields are owned.                                                                       |
| `wire-rs`   | Uses typed reader and writer methods with manually sequenced fields. No layout derive is provided.                        | Reader `finalize` checks exact consumption. `read_ref` can borrow a contiguous field value.                  | Field ordering, lengths and conditional logic must be written by hand. A borrowed value spanning multiple vectored segments cannot be represented as one contiguous slice. |

The `wire-rs` borrow check confirms pointer identity for the contiguous Hotline
field value. The split-frame comparison assembles payloads into a test `Vec`
before decoding the canonical body. It does not measure a zero-copy fragmented
decode path.

The comparison tests cover the declared Hotline header, tagged field and
parameter-list cases, plus Modbus TCP request, successful response and
exception PDU cases. Context is checked against the complete independent wire
literal. The comparative corpus does not exercise the mixed-endian and
bit-aligned declarations in the separate Deku probes.

These tests establish API fit for the exercised layouts. They do not prove
Wireframe reservation accounting, admission limits, shared payload retention,
allocation budgets, direct writes into final frame storage or end-to-end
zero-copy behaviour. The timing and allocation measurements remain separate
from this functional comparison.

## Exact output on wire-rs 0.2.1

The first 20-byte header write returned `ExtraBytes` from writer `finalize()`.
The one-byte control reproduces this after filling its buffer.
`WireCursorMut::is_empty` checks the original slice length regardless of
position. Require a one-byte advance to fail with `InsufficientBytes`, then
compare the entire output with the independent bytes. The reader still uses
`finalize()`. Do not rely on this version's writer finalization for admission.
