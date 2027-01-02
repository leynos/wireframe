# Typed layouts for peer-defined bytes

[ADR 0034][decision] proposes the contract for [#1121][issue]. The
`wire_layout!` and `wire_choice!` macros implement the declaration subset
described below. The executable model illustrates the broader contract. Native
dispatch is tracked in [#1125](https://github.com/leynos/wireframe/issues/1125).

## Layout boundary

The codec supplies one bounded frame and its native metadata. The adapter
chooses an operation from that metadata and immutable typed session context. It
passes a bounded body to the layout after any required assembly. A typed frame
can bypass decoding. Preserve the native reply context separately from the
request, including identifiers needed only by the encoder. A registration binds
one request type to its permitted completion type. Success and exception may
have different layouts, and completion without output is valid only when the
operation declares it.

Wireframe owns these operations, including their public errors and bounds.

- `Decode<Context>` reads from a bounded bit cursor. A successful report
  contains the value and the exact number of bits consumed from the initial
  position. Compute the next position with checked addition. A scoped view
  borrows from the input. An owned decode cannot retain that borrow.
- Prefix decode commits only the successful prefix. On incomplete input,
  preserve the original position and report the minimum additional bits when
  known. The caller supplies more data under the same deadline and work budget.
  At end of input or within an already delimited unit, a short field is
  malformed. Exact decode checks the entire declared range, including explicit
  padding. Leave coalesced bytes outside that range untouched.
- `Encode<Context>` validates the value and computes the exact encoded bit
  length with the same context before reserving output. Round up with checked
  arithmetic. Write forward into a bounded destination and finalize once. Count
  declared padding in the length. Reject an inconsistent count, a short write,
  extra bits or a mismatch with the measured size. Publish only a complete
  result. Discard failed private output before handing it to the sole writer.
  Unmeasurable layouts cannot use direct output.

| Declaration         | Accepted subset for implementation                                                                       | Reject or defer                                                          |
| ------------------- | -------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------ |
| Integers and bits   | Fixed widths, explicit signedness, per-field byte order, bit order and zero padding                      | Host-dependent widths, implicit alignment and unspecified spare bits     |
| Alternatives        | Explicit distinct values or one external selector from typed context                                     | Duplicate tags, conflicting sources and a second copy of an external tag |
| Counts and presence | Prior validated field or immutable context, checked conversion, bounded repetition, conditional presence | Forward references, cycles, unbounded scans and absent required values   |
| Custom field        | One declared subrange, checked size, same cursor and metered sink, exact consumption                     | Raw transport access, seeking, backpatching and unbudgeted scratch       |
| Storage             | Scoped view, charged shared slice or admitted owned value                                                | Escaping session borrows and uncharged owning handles                    |

The spike proved selected private layouts and one fixed two-word expansion. The
[renamed consumer](../tools/layout-consumer/src/main.rs)
exercises the public macros, and the
[compiler tests](../tests/compile_error.rs) check source diagnostics for
invalid declarations. Arbitrary Rust callbacks cannot provide a CPU or memory
sandbox. Admit only audited bounded extensions on an enforced path.

## Declaring fields

Use `wire_layout!` for a named struct with an explicit context type. Fields
appear in wire order. The macro implements `Decode` and `Encode` using the same
cursor and sink as a manual implementation. See the
[standalone consumer](../tools/layout-consumer/src/main.rs) for a request
selected by an external operation and a reply that borrows its payload.

- Use `big(n)` or `little(n)` for one to eight bytes of an unsigned integer.
  A field that cannot represent the decoded value fails. Use `bits(n)` for one
  to 64 bits, most significant first. Use `padded_bits(n)` to check or write
  zeroes through the next byte boundary.
- Use `when(predicate, little(2))`, for example, on an optional value. The
  predicate receives the immutable context. It must give the same answer during
  measurement and writing. The value must agree with that answer.
- Use `bytes(length)` with a borrowed slice or `shared(length)` with
  `ChargedBytes`. Both require a preceding count in bytes. Use
  `LayoutSession::shared_exact` for the latter and supply a view charged to the
  session's budget. A nested view retains the original backing charge.
- Use `big_words(length)` with `BigEndianWords` for a byte-counted sequence of
  big-endian 16-bit values. The length must be even. Each pair consumes one
  element. Use `counted_words(count)` when the prefix counts words directly.
  Both views borrow the input and decode each value on demand.
- Use `nested(length)` for an extension with its own bounded implementation.
  A literal such as `nested(1)` fixes the extent without a wire length field.
  The extension must consume and emit exactly the declared length. It receives
  the same context and cannot seek outside its subrange.
- Use `wire_choice!` for an owned or borrowing enum with one payload per
  variant. A lifetime on the enum ties borrowed payloads to the input. Apply
  `#[cfg]` to declarations, fields or variants to omit their generated
  operations. Only enabled variants participate in the distinct tag check.
  Choose `inline()` for a single tag byte or `external(selector)` for a tag
  supplied by the context. Give each variant a distinct byte literal. The
  external form emits only the payload and rejects a conflicting variant.

On failure, use `LayoutError::category()` for protocol decisions. Inspect
`diagnostic()` for the field path and the starting bit in the entire body. For
example, a short nested payload can identify `data.body` even when the complete
frame turns an incomplete read into a malformed message.

Signed fields, arbitrary repeated records, least-significant-bit-first packing
and seeking are outside this vocabulary. Use a reviewed bounded extension for
other supported representations. These macros do not register a handler or
decide a protocol's response to a malformed frame.

## Failure and ownership

Classify a failure before mapping it to a protocol action. Preserve a bounded
field path, bit offset and optional diagnostic source through
`std::error::Error::source`. Branch on the Wireframe category alone. No backend
downcast, peer bytes or backend-specific type belongs in the API.

| Category            | Example                                                       | Disposition                                                         |
| ------------------- | ------------------------------------------------------------- | ------------------------------------------------------------------- |
| Incomplete prefix   | First byte of a two-byte integer                              | Retain the prefix within its allowance                              |
| Malformed unit      | Invalid padding, contradictory length or truncated frame body | Reject this unit before dispatch                                    |
| Unsupported variant | Well-formed unknown operation                                 | Follow the adapter's unknown-operation policy                       |
| Trailing data       | Exact body contains an extra octet                            | Reject without consuming the next frame                             |
| Limit refusal       | Count, retention or work exceeds policy                       | End this attempt immediately, with no retry through another decoder |
| Output failure      | Sink error or measured size differs from bytes written        | Discard partial output and settle the operation once                |

Use the [RFC 0007 reservation model][limits]. Validate finite, positive limits
at policy construction. Check parent capacity and protected reserves. Reject
invalid configurations. Acquire all applicable host, generation, key and stage
charges together or roll them all back.

1. Bound input and output separately, including framing overhead. Validate
   lengths, bit offsets, count times width and available input before any
   count-driven allocation. Reject arithmetic overflow. An over-limit count
   remains terminal even if its body is incomplete.
2. Bound field and element counts, nodes, metadata and nesting independently
   of bytes. Charge entry before descending, including zero-length children.
   Debit work for scans, sizing, conversion and emission before each step.
   Prefix retries retain the cumulative work charge.
3. Reserve capacity before allocating decoded values, scratch, assembled data
   or output. A retained slice keeps the entire backing allocation charged once
   until the last owner drops it. Each additional view consumes an item permit.
   Reserve destination occupancy before transferring ownership. Cancellation
   releases only resources no longer owned.
4. End scoped inspection before asynchronous dispatch. Movable work owns
   `Send` values or reservation-backed handles. Forward shared bytes unchanged.
   An edit takes exclusive storage when available or reserves a copy before
   detaching. A failed edit leaves the original intact.

For P shared payload bytes, require identical addresses, zero serializer copies
and no payload-sized allocation. For fresh output, write P once with at most
one payload-sized allocation. Measure scratch, sizing passes, hook edits and
transport framing separately. The client copy observed in #1150 remains a
failure for the shared path. The historical Bincode controls remain until
equivalent production witnesses receive review.

## Conformance cases

The adapter implementation in `src/layout/` tests the following properties.
Reader and writer tests live in `src/layout/tests/`. Integration coverage lives
in `tests/layout_handoff.rs` and `tests/metadata.rs`.

- Decode and re-encode valid bodies. Compare the output with independently
  packed bytes and the consumed bit count with the measured length.
- Try each incomplete prefix and check that the caller can retry from the
  same position. Spend work on each attempt, including unsuccessful ones.
- Reject excess counts and derived sizes before allocation. Runtime cases cover
  arithmetic overflow and reservation boundaries. The bounded Kani harness in
  `src/layout/collection.rs` checks collection admission for counts through 255
  and arbitrary widths and capacities. It verifies that arithmetic overflow and
  excessive element counts prevent a reservation attempt. The callback models
  capacity refusal without invoking an allocator.
- Keep shared storage charged across view creation and different drop orders.
  Release the backing charge exactly once, when the final owner goes away.

The [field tests](../tests/layout_declarations.rs) and
[choice tests](../tests/layout_choice.rs) exercise the declarations from
[#1123](https://github.com/leynos/wireframe/issues/1123). Production backend
selection and independent peer compatibility are still open.

## Executable examples

This small protocol uses the operation from the header and a negotiated flag.
Its optional custom field is one bounded digit. The body contains no operation
tag. The reply type differs from the request. Run `make test-doc` to check the
examples, including rejection of an incompatible handler. The
[model tests](../tests/typed_layout_model.rs) exhaust the one-byte field and
generate operation codes, flags, addresses and body lengths.

The [shared model](../tests/common/typed_layout_model.inc) defines `READ`. This
constant declares the operation code, the condition for reading the extra
field, its bounded decoder and the request-to-reply function. The model fixes
the address to one big-endian word. The field receives only its one-byte
subrange. For the macro syntax, see [Declaring fields](#declaring-fields).

<!-- tested-example: typed-layouts-001 -->
```rust
# mod shared { include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/common/typed_layout_model.inc")); }
use shared::model::{Fault, Header, Reply, Request, READ};

# fn main() -> Result<(), Fault> {
let plain = Header { operation: 3, has_digit: false };
let extended = Header { has_digit: true, ..plain };
assert_eq!(READ.decode(Header { operation: 4, ..plain }, &[0, 7], 1), Err(Fault::Unsupported));
assert_eq!(READ.decode(plain, &[0], 1), Err(Fault::Malformed));
assert_eq!(READ.decode(extended, &[0, 7, 9, 1], 1), Err(Fault::Trailing));
let request = READ.decode(plain, &[0, 7], 1)?;
let handler: fn(Request) -> Reply = READ.handler;
assert_eq!(handler(request), Reply(true));
assert_eq!(READ.decode(extended, &[0, 7, 9], 1), Ok(Request { address: 7, digit: Some(9) }));
assert_eq!(READ.decode(extended, &[0, 7, 9], 0), Err(Fault::Limit));
assert_eq!(READ.decode(extended, &[0, 7, 10], 1), Err(Fault::Malformed));
assert_eq!(READ.decode(extended, &[0, 7], 1), Err(Fault::Malformed));
assert_eq!(READ.decode(plain, &[3, 0, 7], 1), Err(Fault::Trailing));
# Ok(())
# }
```

A handler returning the request cannot satisfy this operation's registration.
The [compile-time fixture](../tests/ui/typed_layout_registration_mismatch.rs)
pins the type error illustrated below.

<!-- tested-example: typed-layouts-002 -->
```rust,compile_fail,E0308
# mod shared { include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/common/typed_layout_model.inc")); }
use shared::model::{Operation, READ};

let invalid = Operation { handler: |request| request, ..READ };
```

[issue]: https://github.com/leynos/wireframe/issues/1121
[decision]: adrs/adr-0034-bounded-typed-layouts.md
[limits]: rfcs/rfc-0007-budgets-scheduling-and-assembly.md
