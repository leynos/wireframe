# Architectural decision record (ADR) 005: serializer abstraction beyond bincode

## Status

Accepted.

Amended by ADR-0033 (2026-12-23), pending acceptance. See
[Amendments](#amendments).

## Date

2025-12-30 (accepted update: 2026-02-22).

## Context and Problem Statement

Wireframe currently couples `Message` to `bincode` by requiring `Encode` and
`BorrowDecode` implementations. The `Serializer` trait does not remove this
dependency, so users who want wire-rs, Protocol Buffers, or Cap'n Proto must
either wrap their data in bincode-compatible types or fork the library. This
leaks a concrete serialization choice into otherwise protocol-agnostic routing
and framing, and it blocks metadata-aware decoding (for example, deriving a
schema version from frame headers). The router design document explicitly
targets derivable encoders/decoders, and message versioning is expected to be
an evolution path.[^router-design][^message-versioning]

Message encoding/decoding must be decoupled from bincode while preserving
backward compatibility and performance.

## Decision Drivers

- Support alternative serialization formats without forking.
- Preserve existing bincode-based integrations where possible.
- Allow deserialization to access protocol metadata for version negotiation.
- Keep the encoding/decoding surface ergonomic for handler authors.
- Maintain low allocation overhead and avoid unnecessary copies.

## Requirements

### Functional requirements

- Allow callers to select a serializer without changing the message model.
- Provide a migration path for existing `Message` types.
- Support metadata-aware decoding for schema/version negotiation.

### Technical requirements

- Keep error types explicit and mappable to `WireframeError`.
- Maintain `Send + Sync + 'static` safety for async connection handling.
- Avoid global trait objects on hot paths unless necessary.

## Options Considered

### Option A: keep the bincode-only `Message` trait (status quo)

Continue to require `bincode` traits and document adaptor strategies for other
serializers.

### Option B: introduce a serializer-agnostic message boundary (preferred)

Introduce a new `MessageBody` (or similar) trait that is independent of
`bincode`, along with a `SerializerAdapter` that bridges to concrete
serializers. Provide bincode and optional wire-rs/Serde adaptors, with a
migration path for existing `Message` types.

### Option C: adopt wire-rs as the primary serializer

Move `Message` to wire-rs `Encode`/`Decode`, ship bincode as a compatibility
layer, and update examples and docs accordingly.

| Topic                        | Option A: status quo | Option B: adaptor | Option C: wire-rs |
| ---------------------------- | -------------------- | ----------------- | ----------------- |
| Alternative serializers      | Poor                 | Strong            | Strong            |
| Backward compatibility       | Full                 | High              | Medium            |
| Metadata-aware deserializing | Poor                 | Strong            | Strong            |
| Performance risk             | Low                  | Medium            | Medium            |
| API churn                    | Low                  | Medium            | High              |

_Table 1: Trade-offs between serialization abstraction options._

## Decision Outcome / Proposed Direction

Adopt Option B: introduce a serializer-agnostic message boundary with adaptor
traits. Provide a bincode adaptor to preserve existing behaviour, and supply
optional wire-rs or Serde adaptors to reduce boilerplate. This allows frame
metadata to participate in deserialization, supports version negotiation, and
avoids committing Wireframe to a single serializer.

Accepted implementation details:

- `message::EncodeWith<S>` and `message::DecodeWith<S>` define serializer-aware
  adaptor boundaries used by `Serializer`.
- `message::DeserializeContext` carries parsed frame metadata into
  `Serializer::deserialize_with_context`.
- `Serializer` now supports `deserialize_with_context` with a default fallback
  to `deserialize`, preserving existing serializers.
- Existing bincode-centric flows remain source-compatible through the
  `message::Message` compatibility layer.
- Legacy `Message` compatibility is now an explicit serializer opt-in through
  `serializer::MessageCompatibilitySerializer`, avoiding blanket impl lockout
  for serializer-specific adaptors.
- An optional Serde bridge ships behind feature `serializer-serde` via
  `message::serde_bridge::{SerdeMessage, IntoSerdeMessage}` plus
  `serializer::SerdeSerializerBridge`.

## Goals and Non-Goals

### Goals

- Allow multiple serializers without forking Wireframe.
- Keep the handler API stable where feasible.
- Enable metadata-aware decoding for version negotiation.

### Non-Goals

- Replacing all existing message types in a single release.
- Implementing message version negotiation in this ADR (tracked separately).

## Migration Plan

### Phase 1: new abstractions

- Introduce `MessageBody` (or equivalent) and `SerializerAdapter` traits.
- Implement a bincode adaptor that preserves current behaviour.
- Add optional adaptors for wire-rs and Serde-based serializers.

### Phase 2: integration and compatibility

- Update `WireframeApp`/`Serializer` plumbing to accept the new adaptor.
- Provide blanket implementations or shims for existing `Message` types.
- Deprecate direct reliance on bincode traits in public APIs.

### Phase 3: documentation and validation

- Update the user guide with migration examples.
- Add tests covering mixed serializers and metadata-aware decoding.

## Known Risks and Limitations

- Adapter layering may increase type complexity for downstream users.
- Supporting multiple serializers can increase maintenance overhead.
- Metadata-aware decoding requires a clear definition of what metadata is
  exposed and when it is safe to consume it.
- The current `Serializer::serialize` contract returns `Vec<u8>`. App outbound
  encoding therefore still converts serialized messages into `Bytes` before
  codec wrapping. This keeps the 2026-06-05 audit refactor behaviour-preserving
  and source-compatible, but it retains one allocation-backed buffer handoff on
  outbound response paths. That cost is acceptable for the audit milestone
  because changing the serializer return type would be a public contract change
  with broad downstream impact. The zero-copy migration is tracked in
  <https://github.com/leynos/wireframe/issues/538> and should be reviewed
  before the next public API-breaking release or during the zero-copy frame and
  payload roadmap work.

### Deferred zero-copy serializer output migration

Issue #538 owns the deliberate migration away from `Vec<u8>` serializer output.
The expected implementation steps are:

- Choose the public byte container for serializer output, aligning with the
  zero-copy frame and payload roadmap.
- Change `Serializer::serialize` and serializer adaptor implementations to
  return that container.
- Update app outbound helpers such as `encode_message_frame` and
  `send_response_framed` to remove `Bytes::from(Vec<u8>)` conversion points.
- Validate compatibility and performance with existing bincode, Serde bridge,
  app response, and codec-driver tests.
- Add targeted regression tests for the selected zero-copy behaviour where the
  chosen container exposes observable ownership or sharing semantics.

## Outstanding Decisions

- Decide whether envelope encoding should remain compatibility-first bincode
  for `Message` implementers across all serializers, or move to stricter
  serializer-specific envelope adaptors in a future major release.
- Evaluate whether a wire-rs bridge should be added alongside the Serde bridge
  in a follow-up roadmap item.

## Architectural Rationale

Decoupling the serialization boundary aligns with Wireframe’s goal of being a
protocol-agnostic router and enables future version negotiation without forcing
a single serializer choice. Adapter-based boundaries preserve backward
compatibility while providing a clear path for modern, derivable encoders and
decoders.

[^router-design]: `docs/rust-binary-router-library-design.md`.

[^message-versioning]: `docs/message-versioning.md`.

## Proposed serializer-output addendum — 2026-10-20

Status: proposed; not accepted. This proposal is linked to the
[issue #538 migration plan][serializer-output-plan]. It does not alter the
accepted serializer decision above.

The proposed migration changes `Serializer::serialize`,
`EncodeWith::encode_with`, and the optional
`SerdeSerializerBridge::serialize_serde` together to return `PayloadBytes`.
Existing vector-producing implementations can use the finite
`PayloadBytes::from_vec` compatibility conversion; callers that require a
vector can use `into_vec`. No `serialize_to_vec` method is proposed.

The proposed wrapper is a minimal owned, immutable wrapper over `Bytes`.
Bincode output is written directly into `BytesMut` and frozen before hand-off
to codecs, avoiding a mandatory intermediate `Vec<u8>`. The proposal leaves
wire encoding, decode contracts, errors, client hook signatures, and public
testing-helper results unchanged. Pointer-sharing, wire-equivalence, and
feature coverage are required before roadmap item 11.1.2 can be completed. The
ADR 009 amendment must be accepted before implementation.

[serializer-output-plan]:
../execplans/issue-538-plan-zero-copy-serializer-output-migration.md

## Amendments

### Native protocols

Superseded in part for native protocols by proposed
[ADR 0033](adr-0033-native-wire-contract.md) on acceptance.

Keep the optional serializer bridge and metadata-aware decoding. Native layouts
must work without a serializer bound or bincode compatibility. The peer
determines the representation of each field.

## Addendum: 2026-12-24 — native adapters bypass the serializer

The accepted decision above keeps the `Serializer` abstraction on the envelope
path. Roadmap item 21.1.1 adds `wireframe::adapter`, where a `NativeAdapter`
receives complete native frames and returns native request and completion
types. No `Serializer`, bincode trait, `Envelope`, `PacketParts`, numeric route
or integer correlation value appears in the native boundary's bounds or
signatures. The serializer implementations and their migration path remain
unchanged for envelope applications.
