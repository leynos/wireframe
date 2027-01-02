# Deku layout adapter

The private adapter in `src/native/` uses Deku 0.21.0 with the `std` and `bits`
features. The spike package disables Deku's default features and opts into
descriptive errors for this comparison. The adapter lives in the test-only
module and does not change Wireframe's production dependencies.

## Layout boundary

`layout.rs` derives read and write implementations for the Hotline header,
tagged fields, parameter lists, and the Modbus request, response and exception
PDUs. The field order, widths and byte order come from the peer layouts
recorded in [the vector provenance](vectors.md). Modbus transaction and unit
identifiers, and Hotline header metadata, stay outside the PDU or field body.

`decode` takes the exact `wire[body_range]` slice. It checks Hotline header
context and Modbus MBAP identifiers against the full independent wire literal.
It returns the decoded value, consumed bit count, bit offset, and a borrowed
suffix of unread whole bytes, with any unread bits in the current byte listed
separately. Callers can use `is_exact_for` to reject any trailing input. A
partial-byte result keeps the consumed bit offset and bit remainder explicit.

`encode` writes only the selected layout bytes. Native envelope and MBAP fields
are checked separately against the independent full wire vector. This keeps
protocol framing outside the Deku layout comparison.

## Bounded reads and writes

`limits.rs` validates the parameter count, every field length, aggregate
parameter size and Modbus register count before derived count fields can
allocate a `Vec`. The same checks cover output values before their owned copies
are made. A refused count or size returns a terminal `NativeError::Limit`.
There is no fallback parse after refusal.

This safety path scans counted input once for admission, then Deku reads it
again into the typed values. The extra sizing pass is part of the evidence and
must be included when timing this approach.

The writer uses a grow-on-demand sink with a byte ceiling. It accepts a query
for the current position and rejects seeking elsewhere. If a derived writer
hits the ceiling, the sink records the attempted size and the adapter returns a
terminal output-limit error. Any partial prefix in that internal sink is
discarded with the failed encode call.

## Bounded custom field

The [custom field](src/native/custom.rs) implements Deku's reader and writer
traits by hand for a tagged byte string. The adapter checks the declared length
against both the field limit and the available input before invoking the reader
on that exact range. The reader receives no subsequent field. The adapter
verifies consumption and returns the untouched suffix to its caller. The writer
admits the whole field before writing the tag or length and checks the final
size. A refused operation returns the relevant resource category without
falling back to another parser.

Deku 0.21.0 checks the remaining length for `ReadExact` by seeking to the end
and restoring the cursor before allocating. Those seeks stay inside the
admitted slice. This implementation needs a seekable memory cursor and cannot
run directly on a forward-only transport.

This field owns its value. Its successful decode can allocate once the range is
admitted. Third-party Rust extensions can still allocate or spin outside the
adapter, so an enforced path needs reviewed extensions.

## Bit and conditional probes

The focused probe combines three and five-bit fields, a little-endian word, and
a tail field controlled by context. A separate three-bit type shows that
`Writer::finalize` pads the last byte and that `Reader::bits_read` reports only
the three meaningful input bits. These probes are not part of the protocol
vectors.

The unit tests compare every independent vector in both directions. They also
exercise over-budget field counts and sizes, unread byte preservation, mixed
endianness, conditional decoding, finalization and terminal output refusal.
Timing results and Wireframe production-path copy measurements are recorded
separately by the spike owner.

## Range and differential checks

Independent literals establish the peer byte order and the meaning of the
external selector. A round trip alone could preserve the same error on both
paths. The [generated control](src/vectors/control/mixed.rs) reads the packed
octet and the two octets of the little-endian word through generated fields.
Its adapter splits the bits, orders the word and selects the tail. It checks
all eight final three-bit values with five zero bits of padding. See the
[alternative implementations](alternatives.md) for the corresponding cases.

The [count test](src/count.rs) exhausts all 65,536 two-byte count prefixes with
no following words. A count above the probe ceiling must fail before the
decoder reports missing input. The [native tests](src/native/tests.rs) check
every smaller byte budget and the exact and next larger budgets for each
fixture. Decoding can run with zero output capacity and encoding with zero
input capacity. This caught a parameter encoder that also checked the input
limit. The bounded domains make exhaustive enumeration practical. The
[guard tests](src/native/guard_tests.rs) also enumerate register byte counts
and the full two-byte ranges of parameter counts and field lengths. The
[output tests](src/output.rs) reject a one-byte shortfall for every positive
supported output size and exercise exact writes across the one-byte reading
rollover. These checks do not establish limits for arbitrary application
callbacks.
