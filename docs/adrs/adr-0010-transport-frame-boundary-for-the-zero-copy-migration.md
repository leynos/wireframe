# Architectural decision record (ADR) 010: transport-frame boundary for the zero-copy migration

## Status

Accepted

Amended by ADR-0033 (2026-12-23), pending acceptance. See
[Amendments](#amendments).

Accepted on 2026-06-22. Wireframe keeps the connection actor packet-oriented
and makes the codec driver the sole owner of transport-frame emission. Protocol
hooks remain packet-oriented until the app-router response gap is closed under
roadmap item `11.2.1`; no public actor-boundary `Vec<u8>` compatibility shim is
introduced, with the public `CorrelatableFrame for Vec<u8>` bridge removed
under roadmap item `11.2.2` and reviewed under `14.2.1`; and no new
"serializable packet" trait is added because `Packet` plus
`EncodeWith<Serializer>` already expresses that requirement. The remaining
final outbound copy is removed under roadmap item `11.1.2`, and the sole-owner
boundary is guarded under roadmap item `11.2.3`.

Amended by ADR-0030 (2026-12-10). The removal claim is limited to the
contract-forced serializer materialization; see [Amendments](#amendments).

## Date

Proposed 2026-04-12. Accepted 2026-06-22.

## Context and Problem Statement

The inventory in [`frame-vec-u8-inventory.md`](../frame-vec-u8-inventory.md)
shows that the remaining `Vec<u8>` coupling is not only about public payload
APIs. The transport pipeline also has an architectural boundary problem:

- `ConnectionActor` operates on types satisfying
  `FrameLike + CorrelatableFrame + Packet`.
- The default codec frame type is `Bytes`, which does not satisfy those actor
  traits.
- The current server path therefore routes actor output through `Envelope` and
  lets the codec driver perform the final `serialize -> wrap_payload` step.
- Protocol hook alignment across the actor and codec boundary is still a
  follow-up concern after roadmap item 9.3.1.

The zero-copy migration needs an explicit long-term boundary between actor
logic, protocol hooks, serializer output, and transport frame emission so the
project does not keep `Vec<u8>` bridges alive only because the architecture is
underspecified.

## Traceability

This ADR governs the Epic 284 runtime-boundary work tracked in:

- [`frame-vec-u8-inventory.md`](../frame-vec-u8-inventory.md), especially the
  "`internal-only` runtime surfaces", "Adjacent constraints that matter but do
  not name `Vec<u8>`", and "Resolved direction for epic 284" sections.
- [`zero-copy-frame-and-payload-migration-roadmap.md`](../zero-copy-frame-and-payload-migration-roadmap.md),
  which tracks the dedicated rollout workstream that applies this boundary
  decision and reviews the migration until the codec driver becomes the sole
  owner of transport frame emission. During implementation review, monitor all
  non-driver `FrameCodec::wrap_payload` call sites against this ADR until they
  are removed or relocated into the codec-driver boundary.
- [`roadmap.md`](../roadmap.md), specifically:
  - roadmap item `10.1.3`, which approves the actor and codec-driver boundary;
  - roadmap item `11.1.2`, which removes the final default-path `Vec<u8>` copy
    between serialization and `FrameCodec::wrap_payload`;
  - roadmap items `11.2.1` and `11.2.2`, which implement the boundary and
    move `Vec<u8>`-specific runtime traits or bridges out of the core runtime;
  - roadmap item `11.2.3`, which adds allocation and pointer-reuse regressions
    for the internal actor and codec path;
  - roadmap item `14.2.1`, which reviews whether any runtime-only compatibility
    bridges still need to survive after the breaking release.

## Decision Drivers

- Preserve zero-copy transport framing for the default codec path.
- Avoid expanding `ConnectionActor` bounds just to make codec frame types look
  like packets.
- Keep fragmentation, correlation handling, and protocol hooks explicit.
- Reuse the existing `FramePipeline` direction from roadmap item 9.3.1 where
  it remains sound.
- Minimize public API churn outside the migration's intended scope.

## Options Considered

### Option A: make `ConnectionActor` operate on codec frame types directly

This would require codec frame types such as `Bytes` to satisfy packet- and
correlation-oriented traits, or it would require a new actor-specific wrapper
for every codec frame. That increases coupling between transport framing and
application packet semantics.

### Option B: keep the actor envelope-oriented and let the codec driver own transport frames (preferred)

Under this option, the actor continues to work with `Envelope` or another
packet-shaped type, while the codec driver owns serialization, payload
wrapping, and final transport frame emission. Protocol hooks must be defined
explicitly at whichever boundary they truly need.

### Option C: add a new bridging abstraction that makes codec frames actor-compatible

This could formalize the boundary, but it also risks creating a second layer of
wrapper types whose only job is to satisfy the actor's existing bounds. That
adds complexity without necessarily removing copies.

| Topic                       | Option A: actor on codec frames | Option B: actor on envelopes | Option C: bridge layer |
| --------------------------- | ------------------------------- | ---------------------------- | ---------------------- |
| Zero-copy default path      | Good                            | Good                         | Medium                 |
| Actor/transport separation  | Weak                            | Strong                       | Medium                 |
| Required trait expansion    | High                            | Low                          | Medium                 |
| Implementation complexity   | High                            | Medium                       | High                   |
| Fit with roadmap item 9.3.1 | Weak                            | Strong                       | Medium                 |

_Table 1: Trade-offs for the actor and transport-frame boundary._

## Decision Outcome

Adopt Option B: keep the actor packet-oriented, and make the codec driver the
only component that owns transport frame emission.

The accepted direction is:

- `ConnectionActor` continues to reason about packet-shaped values such as
  `Envelope`. In production, the actor remains generic over packet semantics
  rather than over transport frame buffers.
- The serializer and codec driver own the final
  `packet -> bytes -> transport frame` transition. Today the only production
  `FrameCodec::wrap_payload` caller is the codec-driver path in
  `src/app/outbound_encoding.rs`.
- Protocol hooks remain packet-oriented. The codec driver hosts serialization
  and transport framing, not a second transport-frame hook surface.
- `Vec<u8>` frame bridges are removed from the core runtime once the approved
  codec-driver path is proven. `Packet for Vec<u8>` stays test-only, while the
  public `CorrelatableFrame for Vec<u8>` bridge leaves the core runtime in the
  breaking release governed by roadmap items `11.2.2` and `14.2.1`.

This closes roadmap item `10.1.3` and the corresponding zero-copy migration
roadmap item `1.1.3`. Runtime implementation is intentionally deferred to
roadmap items `11.1.2`, `11.2.1`, `11.2.2`, and `11.2.3`.

## Goals and Non-Goals

### Goals

- Keep transport framing and packet semantics decoupled. This ADR now records
  that boundary; roadmap item `11.2.1` implements any remaining runtime
  alignment.
- Remove accidental `Vec<u8>` dependencies at the actor boundary. The
  production boundary decision is accepted here; bridge removal is sequenced
  under roadmap item `11.2.2`.
- Give the zero-copy migration a stable place to enforce pointer reuse and
  allocation tests. Roadmap item `11.2.3` adds the regression coverage and the
  guard against new non-driver production `wrap_payload` callers.

### Non-Goals

- Redesign the full protocol hook API in this ADR.
- Force every custom codec frame to implement packet semantics.
- Remove all test-only `Vec<u8>` helpers immediately if they still provide
  migration value.

## Migration Plan

### Phase 1: formalize the packet-to-frame boundary

Document which component owns serialization, protocol hook invocation, and
`wrap_payload`, and update the runtime so that ownership is reflected in code
where any gap remains. The accepted owner is the codec driver. The known
app-router `before_send` asymmetry is closed under roadmap item `11.2.1`; guard
coverage for new non-driver production `wrap_payload` callers is added under
roadmap item `11.2.3`.

### Phase 2: remove obsolete core bridges

Delete or move `Vec<u8>`-specific core frame bridges once the actor no longer
needs them for production behaviour. `Packet for Vec<u8>` remains in test
support. `CorrelatableFrame for Vec<u8>` is a public production impl, so its
removal is a breaking-release change tracked under roadmap items `11.2.2` and
`14.2.1`.

### Phase 3: validate the boundary

Add regression coverage showing that the default codec path stays zero-copy and
that correlation, fragmentation, and protocol hooks still run at the intended
stage.

## Known Risks and Limitations

- Protocol hooks stay packet-oriented. The current limitation is narrower:
  `before_send` fires for actor-driven push and multi-packet frames, but not
  yet for app-router responses routed through `FramePipeline`. Roadmap item
  `11.2.1` owns that closure.
- If the codec driver becomes the only framing boundary, its tests must carry
  more of the performance and correctness burden than they do today.
- Some example or test harness code may continue to use `Vec<u8>` as a
  convenience type even after the production boundary is cleaned up.
- The final serializer-to-codec bridge still materializes `Vec<u8>` before
  converting to `Bytes`. Roadmap item `11.1.2` and issue
  <https://github.com/leynos/wireframe/issues/538> own the `Bytes`-native
  serializer contract that removes this copy.
- The project needs guard coverage against future non-driver production
  `FrameCodec::wrap_payload` callers. Roadmap item `11.2.3` owns that guard.

## Tracked transport-frame call sites

At acceptance time, the sole production `FrameCodec::wrap_payload` caller is
`src/app/outbound_encoding.rs`, which sits inside the codec-driver boundary and
performs the current `Serializer::serialize -> Bytes::from -> wrap_payload`
transition. Other `wrap_payload` call sites are tests, examples, test helpers,
or testkit support.

Roadmap item `11.2.3` must add a guard that fails if a new non-driver
production caller appears. Until that guard exists, reviews should verify this
inventory manually.

## Resolved Decisions

- Which existing protocol hooks should move to the codec-driver boundary, and
  which should remain packet-oriented? Existing hooks remain packet-oriented
  and continue to run against `Envelope` before serialization. The codec driver
  does not gain a new transport-frame-level hook surface. The app-router
  response `before_send` gap is documented as a limitation and tracked under
  roadmap item `11.2.1`.
- Should any remaining `Vec<u8>` bridge live in `test_support`, a feature-gated
  compatibility module, or nowhere at all? No public feature-gated
  actor-boundary compatibility shim is introduced. `Packet for Vec<u8>` stays
  in test support. The public `CorrelatableFrame for Vec<u8>` impl leaves the
  core runtime under the breaking-release work in roadmap item `11.2.2`, with
  retained bridges reviewed under roadmap item `14.2.1`.
- Does the project need a new internal trait to express "serializable packet"
  separately from transport frame semantics? No. The existing `Packet` trait
  composed with `EncodeWith<Serializer>` already expresses "a packet that can
  be serialized"; `Envelope` satisfies both. Adding a bridging trait would
  recreate rejected Option C without removing copies.

## Architectural Rationale

Roadmap item 9.3.1 already established that treating codec frames and actor
packets as the same abstraction leads to awkward constraints, especially when
the default codec frame is `Bytes`. Making the codec driver the explicit
transport-frame boundary preserves that lesson, supports the zero-copy goal,
and avoids rebuilding actor semantics around transport-specific frame types.

## Addendum: application response `before_send` (2026-11-02)

The limitation recorded under Known Risks and Limitations is closed.
`FramePipeline` now owns the per-connection `ProtocolHooks` and
`ConnectionContext`, so `before_send` runs for application handler responses as
well as actor-driven frames. The hook runs after serialization and
`FrameCodec::wrap_payload`, immediately before the transport write. Each
connection constructs its own `ProtocolHooks` and `ConnectionContext`, so
per-connection context and callback instances are not shared. State held by a
shared `WireframeProtocol` implementation is still shared by every connection
that installs it.

Two boundaries remain as designed. The direct response helpers (`send_response`,
`send_response_framed`, and `send_response_framed_with_codec`) bypass the
hook, and actor-owned push and streaming traffic keeps its own hook pipeline.
Hook output must fit the codec's `max_frame_length`. The pipeline does not
check this limit. The default `LengthDelimitedFrameCodec` rejects an oversized
frame, so the send fails and the frame is not written. A custom encoder defines
its own behaviour for an oversized frame, so it must enforce `max_frame_length`
itself.

## Addendum: reconciled hook boundary (2026-11-03)

This amendment supersedes the deferral wording in the Status, Decision Outcome,
Known Risks and Limitations, Resolved Decisions, and Migration Plan sections
above. It records the boundary as implemented, and keeps the separate zero-copy
work open.

The codec driver remains the only component that owns transport frame emission.
It now also applies the existing `before_send` hook to the serialized,
codec-wrapped frame, immediately before the transport write. The hook therefore
runs on the frame payload rather than on the exact bytes the socket receives: a
custom encoder may still add its own header or trailer after the hook returns.
No new transport-frame hook surface is introduced, and actor-driven push and
streaming traffic keeps its own packet-oriented hook pipeline.

The zero-copy migration is unaffected and remains unfinished. The serializer
still materializes `Vec<u8>` before converting to `Bytes`, tracked by roadmap
item `11.1.2` and issue <https://github.com/leynos/wireframe/issues/538>. The
hook gap itself is closed by this change, but roadmap item `11.2.1` remains
open for the rest of the actor and codec-driver boundary. Roadmap items
`11.2.2` and `11.2.3` also remain open, including the guard against new
non-driver production `wrap_payload` callers under `11.2.3`. This amendment
changes hook invocation only; it does not claim any of that work.

## Addendum: naming the serializer materialization (2026-11-20)

This amendment supersedes the outbound-copy wording in the Status,
Traceability, and Known Risks and Limitations sections above. It names the copy
precisely; it does not change the boundary decision or move any work.

The Status sentence "The remaining final outbound copy is removed under roadmap
item `11.1.2`", the Traceability bullet describing item `11.1.2` as removing
"the final default-path `Vec<u8>` copy between serialization and
`FrameCodec::wrap_payload`", and the Known Risks sentence "The final
serializer-to-codec bridge still materializes `Vec<u8>` before converting to
`Bytes`" all place the copy ambiguously between the two steps. The measurement
now shows where it is.

The copy is the serializer materialization itself: `Serializer::serialize`
returns a payload-sized `Vec<u8>`, and `FrameCodec::wrap_payload` then wraps
the handed-in `Bytes` without copying it. The `Bytes::from(Vec<u8>)` hand-off
between them is also copy-free with `bytes` 1.12.1, for both exact-capacity and
spare-capacity vectors. Item `11.1.2` therefore removes one allocation and one
copy on the outbound default path, and the removal is observed at the
serializer, not at `wrap_payload`.

`src/benchmark_counters.rs` records the copied bytes behind the
`benchmark-counters` feature at four seams: serializer materialization, `Bytes`
hand-off, transport framing in `Encoder::encode`, and inbound deserialization in
`parse_envelope`. The inbound seam is the receive-path counterpart of this
decision; it is the copy roadmap item `11.1.1` removes, and it does not alter
the transport-frame boundary. The per-seam counts and their assertions are
recorded in
[`zero-copy-benchmark-baselines.md`](../zero-copy-benchmark-baselines.md).

## Addendum: boundary evidence and client symmetry (2026-12-24)

This amendment supersedes the "Tracked transport-frame call sites" section
above and the Decision Outcome sentence beginning "Today the only production
`FrameCodec::wrap_payload` caller is the codec-driver path in
`src/app/outbound_encoding.rs`". It records the boundary as evidenced under
roadmap item `11.2.1`, corrects two citations, and leaves the decision itself
unchanged.

The codec-driver boundary covers the client and the server symmetrically. Both
sides are intended to have one driver that owns framing and emission; the
server meets the boundary today and the client does not yet.

The server boundary is implemented. Application responses travel the packet
path: fragmentation, serialization, `FrameCodec::wrap_payload`, the
`before_send` hook, and the write. Protocol-native traffic already carries a
codec frame, so it bypasses `wrap_payload` and runs `before_send` once before
the write: pushes, stream-end terminators, and direct native-frame sends. The
evidence is the real-socket server suite
(`tests/codec_driver_boundary_tcp.rs`), the stage-order witness
(`src/app/codec_driver_tests/stage_order.rs`), the server storage witness
(`src/app/codec_driver_tests/storage_witness.rs`), the in-memory failure suite
(`tests/codec_driver_boundary_failure.rs`), and the `@codec_driver_boundary`
behavioural feature.

The client does not yet have one codec driver. Four packet-path sites each wrap
and emit their own frame: `write_frame` (`src/client/send_pipeline.rs`),
`emit_stream_frame` (`src/client/send_streaming/core.rs`), and `call_payload`
and `call_payload_inner` (`src/client/multiplex/handle.rs`). They are recorded
as deviations to be removed, not as part of the target boundary. Roadmap item
`11.2.4` gives the client one codec driver symmetrical with the server's, and
the client suite (`tests/client_emission_boundary_tcp.rs`) and client storage
witness (`src/client/tests/storage_witness.rs`) characterize the current
emission so that refactor keeps them green. The one-off emission inventory at
this date is five production `wrap_payload` callers: `encode_message_frame`
(`src/app/outbound_encoding.rs`) plus those four client sites. Testkit
(`src/testkit/`) and test helpers are excluded from that count. A new
production caller must be added to the boundary suites and the inventory until
roadmap item `11.2.3` lands the durable guard.

The compile experiment shows the production library does not depend on
`impl CorrelatableFrame for Vec<u8>`: three library feature sets still compile
without it, a `test-support` build fails naming the missing implementation, and
a sensitivity control confirms the check can fail. `impl Packet for Vec<u8>` is
compiled under `test-support` and requires that implementation, so roadmap item
`11.2.2` must move both implementations together.

Roadmap items `11.2.2` and `11.2.3` remain open. `11.2.2` now targets removing
both `Vec<u8>` implementations together, including the `test-support` coupling
just recorded. `11.2.3` targets the durable guard against new non-driver
production `wrap_payload` callers and the allocation and pointer-reuse
regressions. This addendum claims no copy removal.

Two citations are corrected. The bridge-removal review item is roadmap item
`14.1.3`, not `14.2.1` as written above. The "Amended by ADR-0030" status
reference predates that decision's acceptance:
[ADR 0030](adr-0030-removal-criteria-for-the-serializer-materialization.md) is
Accepted on `main` (approved 2026-12-23). Two adjacent findings are filed for
the items that own them: issue
<https://github.com/leynos/wireframe/issues/1140> for the two direct
`Bytes::from` client hand-offs under `11.1.2`, and issue
<https://github.com/leynos/wireframe/issues/1141> for the inbound
`parse_envelope` copy under `11.1.1`.

## Amendments

### Amendment by ADR-0033 (2026-12-24)

[ADR 0033](adr-0033-shared-packet-payload-storage-for-outbound-fragmentation.md)
limits roadmap item `11.1.1` to outbound packet storage on the server and
client fragmentation paths. The inbound `parse_envelope` copy described above
is not removed by that item and remains a later envelope-migration concern; the
transport-frame boundary decision is unchanged.

### Amendment by ADR-0030 (2026-12-10)

[ADR 0030](adr-0030-removal-criteria-for-the-serializer-materialization.md)
supersedes the sentence in the addendum of 2026-11-20 that item `11.1.2`
"removes one allocation and one copy on the outbound default path". The removal
is limited to the contract-forced serializer materialization: a serializer that
returns a shared buffer stops copying, while the Bincode default path still
encodes its typed message once. The transport-frame boundary decision above is
unchanged.

### Native protocols

Superseded in part for native protocols by proposed
[ADR 0033](adr-0033-native-wire-contract.md) on acceptance.

Keep the codec driver as sole owner of transport emission. Packet plus
serializer bounds apply to the packet path. Already encoded native frames pass
once to the writer under the same copy and ownership criteria.
