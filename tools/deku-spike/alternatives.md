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

| Candidate   | Layout and context                                                                                                                                    | Consumption and output                                                                                                  | Main limitation in this comparison                                                                                                                         |
| ----------- | ----------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `binrw`     | Derives byte-oriented `BinRead` and `BinWrite`; imported arguments carry the conditional-tail context. The bit fields use an explicitly packed octet. | Cursor position checks exact reads. The padded probe checks all five low bits. Derived writes target a cursor.          | No bit-field derive attribute is used. The caller packs and splits the three- and five-bit values. Variable byte fields decode into owned `Vec` values.    |
| `bin-proto` | Derives three- and five-bit fields, a context-tagged `Option`, and final padding. A byte pair carries the little-endian word.                         | `decode_all_bytes` requires the full byte extent, including padding. `encode_bytes_ctx_buf` writes into caller storage. | The mixed-endian word is represented as low and high bytes because the derive uses one stream endianness. Variable-length fields are owned.                |
| `wire-rs`   | Uses typed reader and writer methods with manually sequenced fields. No layout derive or bit-field API is used.                                       | Reader `finalize` checks exact reads. `read_ref` can borrow a contiguous field value.                                   | The caller packs and splits bit fields and handles the conditional tail. Writer `finalize` is unreliable in 0.2.1, so output is compared with the literal. |

The `wire-rs` borrow check confirms pointer identity for the contiguous Hotline
field value. The split-frame comparison assembles payloads into a test `Vec`
before decoding the canonical body. It does not measure a zero-copy fragmented
decode path.

The shared corpus tests cover the declared Hotline header, tagged field and
parameter-list cases, plus Modbus TCP request, successful response and
exception PDU cases. Context is checked against the complete independent wire
literal.

The follow-up same-case probes use fixed vectors `b1 34 12 56` and `b1 34 12`
for three high bits, five low bits, little-endian `0x1234`, and a tail selected
by external context. A separate `a0` vector checks value `101` with five zero
padding bits. The bin-proto derive expresses the bit widths and padding
directly. Binrw and wire-rs handle the packed octet with explicit masking
because their tested APIs here are byte-oriented. All three probe
implementations check decoded values, full input consumption, and output
against the fixed literals. For wire-rs 0.2.1, the writer's exact output check
uses the fixed-size output bytes because `finalize()` reports `ExtraBytes` even
after the complete slice has been written, as described below.

The padding probe checks zero padding on binrw and wire-rs. Bin-proto's
`pad_after` consumes padding without validating its value, so this comparison
does not claim that it rejects non-zero final padding.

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
