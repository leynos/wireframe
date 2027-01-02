# ADR 0034: bounded typed layouts

## Status

Proposed. This contract records the scope for implementation review. It does
not select a production backend or amend an accepted ADR.

## Date

2026-12-28.

## Context and problem statement

The native wire contract in [ADR 0033](adr-0033-native-wire-contract.md)
requires typed declarations while leaving peer-specified bytes authoritative.
Issue #1120 compared private Deku layouts with a generated reader, binrw,
bin-proto and wire-rs on the available Hotline and Modbus fixtures. Its
[measurements and limitations](../../tools/deku-spike/README.md) show that the
bounded layouts tested can be implemented with Deku. They also show why backend
traits alone cannot supply the resource contract: an unchecked count allocated
512 bytes on truncated input, and default client wrapping copied a shared
payload.

Following that spike, the maintainer directed implementation of the remaining
issues as a stack above #1150. This permits implementation of a guarded,
private Deku adapter for review. It does not declare Deku the production
backend, qualify the copy requirements, or authorize a release cutover.

Wireframe owns the public layout vocabulary, context, consumption report,
diagnostics and limits. Deku traits, errors and attributes stay inside the
adapter. Every untrusted count, length and derived size must be checked before
allocation or retention. A limit refusal is terminal for the current decode.
Shared backing storage remains charged until its last owner releases it.
Support direct output only when the layout has a checked size and the writer
does not need backpatching. Extensions use the same bounds.

The issue's [typed layout contract](../typed-layouts.md) describes the
supported declaration subset, resource boundaries and conformance cases. It
keeps declaration shape separate from deployed wire obligations.

## Alternatives and compatibility

Prefer Deku for the first implementation because the spike exercised typed
context, bit order and mixed endianness behind a private adapter. The
[comparison](../../tools/deku-spike/alternatives.md) did not establish that the
other libraries fail these cases. It did show the following trade-offs.

- Keep the small generated reader as an independent control. Extending it
  would make Wireframe responsible for every primitive and its diagnostics.
- The [binrw probe](../../tools/deku-spike/src/alternatives/mixed.rs) reads
  and writes a conditional tail using imported context. The caller still packs
  the bit fields by hand, and the variable-length examples own their data.
- The tested bin-proto encoder returns a fresh vector, and the
  newer version exceeds the minimum compiler version.
- The wire-rs reader can borrow contiguous data, but applications would need
  to sequence routine fields manually without another declaration layer.

Do not retry a refused layout through any of these alternatives.

ADR 0004 continues to govern codec selection. ADR 0005 and RFC 0003 retain
their existing boundaries, with native declarations reviewed under ADR 0033.
ADRs 0008–0010 and accepted ADR 0030 Option A remain applicable. The spike
found a client shared-payload copy, so Option A's production criteria remain
unproven. RFCs 0004–0007 govern the writer, negotiation, framing and resource
reservations. RFC 0008 governs independent peer evidence.

This proposal changes no bytes required by deployed peers. Existing packet APIs
and Bincode paths remain until an independently reviewed migration meets the
relevant issue criteria. Phase 11.1.1 packet storage, 11.1.2 serializer work
and 12.2.1 hooks remain distinct. The spike's prototype does not complete
roadmap task 21.1.4 or establish alpha3 readiness.

### Migration decisions by consumer

Follow the 2026-12-23 amendment to ADR 0009. Migrate alpha callers together
without a default source shim. Independently capture deployed bytes before
removing a format. Preserve those bytes or review an explicit version
transition with affected consumers. Lack of deployment evidence leaves that
obligation open.

| Consumer                                         | Disposition and evidence                                                                                                                                   |
| ------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Native adapters and handlers                     | Keep peer framing, externally selected bodies and distinct completions. Validate Hotline and Modbus with independent peers in #1128.                       |
| Packet messages, custom codecs and Serde callers | Retain ADR 0005's bridge during migration. Replace compulsory Bincode bounds in both feature graphs and preserve codec choice.                             |
| Server, raw replies, client and pool             | Revise the draft [#538 plan][plan] before 11.1.2.1. Verify both codecs, #1140 hand-offs and fresh and shared paths in #1124. Account for #1141 separately. |
| Hooks and packet storage                         | Retain edit-on-demand work in 12.2.1 and packet storage in 11.1.1. Keep hook copies outside no-hook measurements.                                          |
| Preambles and rejection callbacks                | Preserve the 1 KiB cap, typed rejection, tail and fixed-width big-endian vectors in #1126. Replace backend-specific diagnostic types.                      |
| Bundled envelope, FRAG and reassembly            | Freeze independent standard Bincode vectors including width transitions before #1127. Retain assembly limits and expiry.                                   |
| Testing companion, examples and downstream users | Replace `drive_with_bincode`, fixtures and examples together. Check both packaged crates and feature graphs in #1129 before retiring controls.             |

Payton approved ADR 0030 Option A in [#1135][review]. Its copy and allocation
criteria remain binding while timing calibration proceeds in #1134. The
proposed native exceptions to ADRs 0005 and 0010 remain under ADR 0033. The
maintainer reviews this proposal and the #538 amendment separately. Neither has
a recorded acceptance here.

## Consequences and review evidence

Review each issue in stack order from #1121 through #1129. Preserve checks for
pre-allocation guards, retained-storage accounting, typed errors, generated
consumer hygiene and independent request and reply fixtures. #1133 separately
owns planning the writer phases and acceptance tasks after #1120 closes.

The spike reports private Deku layouts passing its Hotline and Modbus fixtures,
but its allocation and timing measurements are prototypes. Production
serializer, dispatch and writer paths still need their own evidence. The
default client copy must be eliminated before claiming ADR 0030's
shared-payload criteria.

## Addendum: adapter implementation review, 2027-01-01

The private adapter now lives in `src/layout/`. Its reader and writer test
bounded byte and bit fields, exact consumption, conditional data, counts,
checked arithmetic, nested scopes and retained backing charges. Runtime tests
cover incomplete input, cancellation and release of reservations. The
`collection_admission` Kani harness in `src/layout/collection.rs` checks the
count and width arithmetic. An excessive element count or an overflowing extent
skips the reservation callback. The callback can itself refuse a representable
request that exceeds capacity. Reproduce it from the repository root with
`~/.kani/kani-0.67.0/bin/kani-driver src/layout/collection.rs --harness collection_admission`.

This implementation uses private Deku 0.21 primitives in
`src/layout/fields.rs`. That is the backend choice for this adapter only. It
does not select the production backend or establish peer compatibility.
Declaration syntax remains the subject of #1123.

The implementation also makes metadata parse failures terminal by default. An
implementation opts into retrying full deserialization by returning
`ParseFailureDisposition::Fallback` for a recoverable parse error. Resource
limit refusals remain terminal. This records the runtime policy for review
while preserving the ADR's Proposed status.

## References

- [ADR 0030: serializer materialization removal criteria](adr-0030-removal-criteria-for-the-serializer-materialization.md)
- [ADR 0033: native wire contract](adr-0033-native-wire-contract.md)
- [RFC 0003: native message adapter boundary](../rfcs/rfc-0003-native-message-adapter-boundary.md)
- [RFC 0007: budgets, scheduling and assembly](../rfcs/rfc-0007-budgets-scheduling-and-assembly.md)
- [RFC 0008: external adapter conformance harness](../rfcs/rfc-0008-external-adapter-conformance-harness.md)
- [Router library design](../rust-binary-router-library-design.md#protocol-conformance-cases)
- [Deku spike report](../../tools/deku-spike/README.md)

[plan]: https://github.com/leynos/wireframe/issues/538
[review]: https://github.com/leynos/wireframe/issues/1135
