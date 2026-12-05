# Architectural decision record (ADR) 0024: Defer stateful MessageAssembler classification until RFC 0007

## Status

Accepted on 2026-12-04. The shipped `MessageAssembler` and `FrameHeader` remain
unchanged until RFC 0007 defines the connection-local assembly boundary and
accounting contract.

## Date

2026-12-04.

## Context and problem statement

`MessageAssembler::parse_frame_header` is a shared `&self` hook. Under the
shipped call path, it receives the decoded envelope payload bytes after
transport-fragment reassembly and returns either a first-frame or continuation
header with an explicit `is_last` flag.[^1] It receives neither a connection
identity nor the codec's decoded frame, and it cannot access the live
assemblies owned by a connection. Interior mutability alone would not supply
that missing association. The prepared application exposes the assembler as a
borrow, which also pins the shared ownership contract
([prepared-app borrow fixture](../../tests/ui/prepared_app_borrows_message_assembler.rs)).

A protocol whose fragments repeat the same header and whose completion rule is
accumulated body length cannot express those semantics through this hook. The
parser sees each complete payload, but receives no connection state or defined
first/continuation/last marker. For a stateless parser, byte-identical payloads
produce the same result. If repeated frames map to first frames, a second frame
for a live key produces `DuplicateFirstFrame`; if they map to continuations, a
series without an earlier assembly produces `MissingFirstFrame`. Treating each
frame as an independent complete message loses the protocol's multi-frame
body.[^2] In the current contract, completion follows `is_last`; the
accumulated declared length does not itself choose the last frame. This is
consistent with the authoritative-total policy in ADR 0015, which requires
exact declared-length validation once a series is marked complete.[^3]

Hotline demonstrates the constraint. Its fragments repeat a 20-byte header
containing the total size and this part's size; the receiver accumulates by
transaction ID and request/reply state until the total is reached.[^4] The mxd
adapter's `InboundSeriesTracker` therefore tracks inbound series in its codec
and prepends a synthetic `tag | message_key | ... | body_len` header to every
payload for the wireframe assembler to parse.[^5]

The same classification question appears in Advanced Message Queuing Protocol
(AMQP) 0-9-1 content body frames, MySQL continuation packets, Real-Time
Messaging Protocol (RTMP) type-3 chunks, and Transport Layer Security (TLS)
handshake messages split across records. MySQL packets at the maximum payload
size continue into another packet; a shorter packet ends the message.[^6]
Roadmap items
[21.3.4 (MySQL) and 21.3.6 (AMQP)](../roadmap.md#213-prove-generic-negotiation-and-database-sessions)
cover those consumers. RFC 0007 and RFC 0003 own the longer-term redesign.[^7]

## Decision drivers

- Keep adapter-owned protocol keys and completion rules out of core policy.
- Keep byte budgets, concurrent caps, and expiry in wireframe's per-connection
  assembly state.
- Avoid a temporary public API whose semantics RFC 0007 would replace.
- Require a consumer fixture for protocols without first/continuation markers.

## Options considered

### Option A: defer the public extension until RFC 0007

Keep the current payload-only, shared parser. A codec may expose distinguishing
information in the payload as an interim workaround, including a synthetic
prefix, and track its protocol series itself. This preserves current ownership
and parser semantics while documenting the limitation and a measurable future
fixture.

### Option B: expose connection assembly state to the classifier

A state view would require runtime plumbing from each connection's state into
the shared assembler call. It couples classification to core assembly state and
does not by itself define how protocol completion or accounting works.

### Option C: add a segment header variant

A variant such as “segment for key K carrying N bytes; complete at declared
total” would put a protocol completion rule in the generic header model. Its
semantics overlap RFC 0007's proposed accounting and ownership primitives. It
would also change ADR 0015's explicit `is_last` completion contract and require
consumers' exhaustive `FrameHeader` matches to handle the new variant.[^3] It
would still need to define when an adapter's completion rule can differ.

### Option D: pass the codec's decoded frame to the assembler

The `MessageAssembler` trait has no `F` type parameter.[^1] Passing `&F::Frame`
would require changing the assembler binding or lifecycle, or adding an
adapter-defined seam. `WireframeApp::with_codec` retains the configured
assembler when replacing codec type `F` with `F2`.[^8] After transport-fragment
reassembly, the runtime would also need a defined rule for which original codec
header accompanies the assembled payload. Passing the frame alone does not
resolve ownership of connection state.

### Option E: create one assembler per connection

Per-connection instances could hold series state, but they conflict with the
prepared application's borrowed shared assembler contract and require new
ownership and lifecycle plumbing. They also leave the boundary between codec
fragment reassembly and message assembly undefined.

## Decision outcome

Adopt Option A. Defer changes to `MessageAssembler` and `FrameHeader` until RFC
0007 lands. In the interim, an adapter may place the information needed for
classification in the payload presented to the existing parser and keep its
series tracker in the codec. The synthetic prefix in mxd is an example of this
workaround, not a wireframe protocol feature or a recommended native frame
format.

The RFC 0007 fixture at
[markerless assembly](../rfcs/rfc-0007-budgets-scheduling-and-assembly.md#markerless-assembly-fixture)
is the target acceptance criterion. Its protocol supplies a key, declared
total, and part length without first/continuation or last markers. Wireframe
owns byte budgets, the concurrent cap, and expiry; the adapter owns the key and
completion rule.
[Roadmap 21.2.1](../roadmap.md#212-integrate-budgets-duplex-sessions-and-mxd)
tracks that consumer criterion and may fold it into issue
[#1018](https://github.com/leynos/wireframe/issues/1018). The separate
core-side budget and expiry concern is also recorded in
[#1019](https://github.com/leynos/wireframe/issues/1019).

Because this decision defers an interim API extension,
[issue #1020](https://github.com/leynos/wireframe/issues/1020)'s conditional
acceptance criterion for assembling through an interim extension and delivering
streaming chunks is inapplicable here. Chunk-by-chunk streaming remains part of
the future RFC 0007 fixture.

## Consequences

- Positive: the shipped classification limit and the markerless acceptance
  target are recorded for the RFC 0007 redesign, without introducing a
  temporary public API.
- Negative: codecs for markerless protocols must continue tracking their
  series and exposing distinguishing information in payloads. The shipped
  `is_last` flag remains the completion signal; the fixture describes proposed
  behaviour and does not make it available today.

## Goals and non-goals

- Goals:
  - Record the limit of the shipped classification hook.
  - Define a strict markerless fixture for RFC 0007 and roadmap 21.2.1.
- Non-goals:
  - Add a Hotline fragment format or native receiver leniencies to wireframe.
  - Change transport fragmentation or the existing public assembler API.
  - Permit replacement of a declared total or completion on overshoot.

## Known risks and limitations

- Deferring the interface decision leaves the codec-side tracking workaround
  in place until the RFC 0007 redesign is implemented.

## References

[^1]: [`MessageAssembler::parse_frame_header`](../../src/message_assembler/mod.rs)
  and its payload-only call site in
  [`assembly.rs`](../../src/app/frame_handling/assembly.rs).
[^2]: [`state_flow.rs`](../../src/message_assembler/state_flow.rs) and
  [`state_tests.rs`](../../src/message_assembler/state_tests.rs) define and
  exercise duplicate-first and missing-first outcomes.
[^3]: [ADR 0015](adr-0015-declared-total-body-length-is-authoritative.md)
  makes the declared total authoritative and requires exact completion.
[^4]: Hotline
      [fragmentation rules](https://github.com/leynos/hotline-protocol-docs/blob/44ee0e56fce90a1f549c6a1e46e5b71fa1e52c7d/docs/protocol/protocol.md#3-fragmentation-rules)
  and
  [captured framing contracts](https://github.com/leynos/hotline-protocol-docs/blob/44ee0e56fce90a1f549c6a1e46e5b71fa1e52c7d/docs/protocol/session-transport-contracts.md#captured-framing-and-reassembly-boundaries).
[^5]: mxd's
      [InboundSeriesTracker](https://github.com/leynos/mxd/blob/ff8df8d77f9d8a910d7cd209dacca44976e07cd7/src/wireframe/codec/frame.rs#L131-L264)
  and
  [synthetic header, parser, and key derivation](https://github.com/leynos/mxd/blob/ff8df8d77f9d8a910d7cd209dacca44976e07cd7/src/wireframe/message_assembly.rs#L28-L99).
[^6]: [MySQL packet continuation rules](https://dev.mysql.com/doc/dev/mysql-server/latest/page_protocol_basic_packets.html).
[^7]: [RFC 0007](../rfcs/rfc-0007-budgets-scheduling-and-assembly.md) owns
  accounting, deadlines, and the markerless acceptance fixture.
  [RFC 0003](../rfcs/rfc-0003-native-message-adapter-boundary.md) records the
  mxd adapter boundary.
[^8]: [`WireframeApp::with_codec`](../../src/app/builder/codec.rs) retains the
  message assembler while replacing the codec type.
