# Typed layouts for peer-defined bytes

This is the proposed contract for [#1121][issue] and [ADR 0034][decision]. The
names below describe the interface to implement. The examples are executable
contract models. They make no claim that a public derive or native dispatcher
ships today.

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

The spike proved selected private layouts and one fixed two-word expansion.
Require source-local diagnostics and external renamed-crate tests under #1123
before advertising any combination as supported. Arbitrary Rust callbacks
cannot provide a CPU or memory sandbox. Admit only audited bounded extensions
on an enforced path.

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

## Executable examples

This small protocol uses the operation from the header and a negotiated flag.
Its optional custom field is one bounded digit. The body contains no operation
tag. The reply type differs from the request. Run `make test-doc` to check the
examples, including rejection of an incompatible handler.

<!-- tested-example: typed-layouts-001 -->
```rust
#[derive(Clone, Copy)]
struct Header { operation: u8, has_digit: bool }

#[derive(Debug, PartialEq)]
enum Fault { Unsupported, Malformed, Trailing, Limit }

#[derive(Debug, PartialEq)]
struct Request { address: u16, digit: Option<u8> }

#[derive(Debug, PartialEq)]
struct Reply(bool);

fn digit(field: &[u8], allowance: usize) -> Result<u8, Fault> {
    if field.len() > allowance {
        return Err(Fault::Limit);
    }
    match field {
        [value @ 0..=9] => Ok(*value),
        _ => Err(Fault::Malformed),
    }
}

fn decode(header: Header, body: &[u8], allowance: usize) -> Result<Request, Fault> {
    if header.operation != 3 {
        return Err(Fault::Unsupported);
    }
    let [hi, lo, rest @ ..] = body else { return Err(Fault::Malformed) };
    let digit = match (header.has_digit, rest) {
        (true, [_]) => Some(digit(rest, allowance)?),
        (true, []) => return Err(Fault::Malformed),
        (false, []) => None,
        _ => return Err(Fault::Trailing),
    };
    Ok(Request { address: u16::from_be_bytes([*hi, *lo]), digit })
}

fn dispatch(request: Request, handler: fn(Request) -> Reply) -> Reply {
    handler(request)
}

let plain = Header { operation: 3, has_digit: false };
let extended = Header { has_digit: true, ..plain };
let request = decode(plain, &[0, 7], 1).expect("address alone");
assert_eq!(dispatch(request, |r| Reply(r.address == 7)), Reply(true));
assert_eq!(decode(extended, &[0, 7, 9], 1), Ok(Request { address: 7, digit: Some(9) }));
assert_eq!(decode(extended, &[0, 7, 9], 0), Err(Fault::Limit));
assert_eq!(decode(extended, &[0, 7, 10], 1), Err(Fault::Malformed));
assert_eq!(decode(extended, &[0, 7], 1), Err(Fault::Malformed));
assert_eq!(decode(plain, &[3, 0, 7], 1), Err(Fault::Trailing));
```

A handler returning the request cannot satisfy this operation's registration.

<!-- tested-example: typed-layouts-002 -->
```rust,compile_fail
struct Request;
struct Reply(bool);
fn register(_: fn(Request) -> Reply) {}
register(|request| request);
```

[issue]: https://github.com/leynos/wireframe/issues/1121
[decision]: adrs/adr-0034-bounded-typed-layouts.md
[limits]: rfcs/rfc-0007-budgets-scheduling-and-assembly.md
