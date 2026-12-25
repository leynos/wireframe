# ADR 0033: native wire contract

## Status

Proposed. The amendments below take effect on acceptance. They govern the
native path and leave the existing packet APIs available during migration.

## Date

2026-12-23.

## Context and problem statement

A Hotline frame can already contain its transaction token and operation.
Translating it into a second envelope makes the application reconstruct
information the codec already had. Changing serializers leaves that problem in
place. Conversely, handing every field to a handwritten parser forfeits the
complexity reduction required by the [terms of reference][terms].

## Decision outcome

Let the peer specification determine every transmitted field. A pluggable codec
delimits frames. A declaration maps ordinary fields to typed requests and
replies using native metadata and session context. Permit bounded custom field
logic. Preserve typed frames without a second decode. Keep backend traits,
errors and derive syntax behind Wireframe's public interface.

For example, a Modbus TCP reply repeats transaction and unit identifiers. A
local dispatch ticket cannot replace either. An ordered protocol can associate
replies by position without transmitting any identifier.

## Supersession and scope

The following requirements are superseded **for native protocols only**.

- ADR 0001's unconditional stream marker and repeated correlation apply
  only where the protocol defines them. Local completion can emit no bytes.
- ADR 0002's envelope requirement describes the existing client helpers.
  Native assembly may use a declared total and a protocol-specific key.
- ADR 0005's serializer-bound message model and bincode compatibility apply
  to the existing bridge. Native declarations need neither dependency.
- ADR 0010's packet-oriented actor and ADR 0012's serialized packet hook
  sequence describe the packet path. A native adapter can emit a complete
  outbound frame once. Keep one writer and one prepared runtime.
- RFC 0001 section 5.2 records the existing server's bounds. Follow
  [RFC 0008][tests] for independent peers without imposing those bounds.

## Consequences and verification

Retain the ownership and copy criteria of ADRs 0008–0010 and the separate
shared and freshly encoded cases in accepted ADR 0030. Borrow during
inspection. Dispatch owns requests and reply context. Charge shared backing
storage until final release. A refusal ends the decode.

Use [the design cases][cases] and [RFC 0003][native] to verify both wire
directions against independent vectors. Reject mismatched handlers at compile
time. Preserve deployed wire obligations pending explicit review.
[Spike #1120][spike] must establish backend feasibility before selection. This
proposal changes no shipped bytes or release commitments.

[terms]: ../terms-of-reference.md
[cases]: ../rust-binary-router-library-design.md#protocol-conformance-cases
[native]: ../rfcs/rfc-0003-native-message-adapter-boundary.md
[tests]: ../rfcs/rfc-0008-external-adapter-conformance-harness.md
[spike]: https://github.com/leynos/wireframe/issues/1120
