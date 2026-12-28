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
