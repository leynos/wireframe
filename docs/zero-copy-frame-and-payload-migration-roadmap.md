# Zero-copy frame and payload migration roadmap

This roadmap turns [`frame-vec-u8-inventory.md`](frame-vec-u8-inventory.md)
into an implementation plan for epic 284. It keeps transport-frame
substitution, payload-facing API migration, performance validation, and release
rollout as separate workstreams under one breaking-change programme so the work
can be reviewed and delivered in observable increments.

The roadmap assumes the current direction captured by the inventory:

- The default codec path should become `Bytes`-compatible end to end.
- Transport-frame migration and public payload API migration should not be
  treated as one undifferentiated refactor.
- Downstream middleware and client hooks need an editing model that does not
  force avoidable `Vec<u8>` conversions.

## Scope and success measures

In scope:

- Replacing the remaining `Vec<u8>`-centric frame and payload surfaces that
  block zero-copy decode or force the final outbound copy.
- Defining the public API shape for packet, middleware, serializer, and client
  byte-editing surfaces.
- Benchmarking the default codec path and documenting rollout for a breaking
  release.

Out of scope:

- Reworking unrelated body-buffering paths where `Vec<u8>` is not part of the
  frame or payload hand-off contract.
- Runtime protocol negotiation.
- A permanent dual-surface API that keeps `Vec<u8>` and the zero-copy
  alternative equally primary forever.

Success is measured by the following outcomes:

- The default length-delimited path no longer materializes the contract-forced
  serializer copy: a serializer that returns a shared buffer hands its payload
  to `FrameCodec::wrap_payload` with the same address, while the Bincode
  default path keeps its one encode.
  [ADR 0030](adrs/adr-0030-removal-criteria-for-the-serializer-materialization.md)
  states the criterion.
- Public packet, middleware, serializer, and client byte APIs use the
  selected zero-copy representation or an explicit edit-on-demand wrapper.
- Benchmark results are recorded with acceptance thresholds before the public
  API flip lands.
- Release documentation includes a migration guide, a breaking-change summary,
  and compatibility notes for downstream middleware, hooks, and codecs.

## 1. Decision closure and baseline

### 1.1. Resolve the remaining design choices

- [x] 1.1.1. Approve the public byte-container and editing model. See
  [ADR 008](adrs/adr-0008-zero-copy-public-byte-container.md).
  - [x] Confirm the stable read-only representation for packet, middleware,
    serializer, and hook surfaces.
  - [x] Confirm how mutation becomes explicit without forcing every caller to
    clone into `Vec<u8>`.
  - [x] Success criteria: a single approved API direction exists for
    `PacketParts`, `Envelope`, `ServiceRequest`, `ServiceResponse`,
    `BeforeSendHook`, and `Serializer::serialize`.
- [x] 1.1.2. Approve the compatibility and rollout policy. See
  [ADR 009](adrs/adr-0009-rollout-strategy-for-the-vec-u8-to-zero-copy-migration.md).
  - [x] Decide whether the major release carries finite compatibility shims,
    and document their lifetime. Decision: a narrow, finite helper set ships
    in the default build with `#[deprecated]` attributes and is removed in
    the second breaking release after introduction.
  - [x] Decide what compile-time adapters or helper constructors remain for
    `Vec<u8>` callers during the migration window. Decision:
    `PayloadBytes::from_vec` / `into_vec`, the serializer returning the
    stable wrapper (optional `serialize_to_vec` shim), and one
    `BeforeSendHook` adapter constructor; middleware `&mut Vec<u8>` editors
    are removed, and runtime bridges are governed by ADR 010.
  - [x] Success criteria: the release branch has an agreed downstream migration
    story before code changes start landing.
- [x] 1.1.3. Approve the transport-frame boundary for the zero-copy path. See
  [ADR 010](adrs/adr-0010-transport-frame-boundary-for-the-zero-copy-migration.md).
  - [x] Confirm whether `ConnectionActor` remains envelope-oriented or takes on
    codec-frame responsibilities.
  - [x] Confirm where protocol hooks execute when `F::Frame` differs from the
    actor payload type.
  - [x] Success criteria: the actor, codec driver, and protocol hook boundary
    are documented and no longer depend on ad hoc `Vec<u8>` bridges.

### 1.2. Establish performance and migration baselines

- [x] 1.2.1. Define the benchmark matrix for the migration. Requires 1.1.1.
  See the [zero-copy benchmark plan](zero-copy-benchmark-plan.md).
  - [x] Cover inbound decode, middleware pass-through, request-hook mutation,
    and outbound encode for the default codec path.
  - [x] Include at least one non-length-delimited example codec to confirm the
    plan is not length-delimited specific. `FixedHeaderFrameCodec` fills this
    role.
- [ ] 1.2.2. Record baseline measurements and acceptance thresholds. Requires
  1.2.1. Partially delivered: the baselines and proposed thresholds are
  published in
  [zero-copy benchmark baselines](zero-copy-benchmark-baselines.md), but the
  thresholds still need a performance reviewer's agreement, so this item stays
  open.
  - [x] Capture allocations, copied bytes, throughput, and latency for the
    current `Vec<u8>`-bound surfaces. All sixteen matrix rows are captured for
    both codecs and both payload classes, and the copied-byte counts are
    asserted per seam by the test suite.
  - [ ] Set acceptance thresholds that require removal of the contract-forced
    serializer materialization on the shared-buffer path, and forbid more than
    a small agreed regression in throughput or latency. Proposed thresholds now
    cover every measured workload; agreement remains outstanding.
  - [ ] Success criteria: the repository contains a benchmark note or report
    that later phases can compare against directly. The report now covers the
    full matrix and states its measurement choices rather than implying
    coverage it does not have; the open part is reviewer agreement on the
    thresholds.
- [x] 1.2.3. Inventory downstream breakpoints and draft the migration guide
  outline. Requires 1.1.2. See the
  [zero-copy migration guide outline](zero-copy-migration-guide-outline.md).
  - [x] List the exact public signatures that will change.
  - [x] Capture before-and-after examples for middleware, hooks, serializers,
    and custom codecs.

## 2. Internal zero-copy foundations

### 2.1. Remove the remaining internal `Vec<u8>` bottlenecks

- [ ] 2.1.1. Introduce the chosen internal byte abstraction for packet payloads
  and outbound serialization. Requires 1.1.1.
  - [ ] Update the serializer boundary so the default path can hand encoded
    payload bytes to the codec without an intermediate `Vec<u8>` round-trip.
  - [ ] Success criteria: the default outbound path is capable of reusing
    shared byte storage end to end.
- [ ] 2.1.2. Convert `PacketParts` and `Envelope` to the new payload
  representation. Requires 2.1.1.
  - [ ] Preserve explicit adapter constructors or conversions defined by the
    rollout policy from 1.1.2.
  - [ ] Update packet reconstruction points in app routing and response
    handling.
- [ ] 2.1.3. Update internal channels and helper structs that still pin
  `Vec<u8>` without needing to. Requires 2.1.2.
  - [ ] Cover dead-letter queue hand-offs, response forwarding, and any
    zero-copy-capable internal replay buffers.

### 2.2. Stabilize the actor and codec-driver boundary

- [ ] 2.2.1. Implement the boundary chosen in ADR 010. Requires 1.1.3.
  - [x] Ensure the default server codec path does not regain a hidden copy while
    crossing between actor output and transport frame emission.
  - [x] Keep correlation, fragmentation, and protocol hook behaviour explicit on
    the server.
  - [ ] Give the client one codec driver symmetrical with the server's (roadmap
    item 11.2.4).

  Server evidence: `EV-tcp-suite`, `EV-bdd`, `EV-stage-order`,
  `EV-storage-witness`, `EV-bridge-independence`, and `EV-no-production-diff`
  in the
  [11.2.1 ExecPlan](execplans/11-2-1-zero-copy-actor-and-codec-driver-boundary.md#artefacts-and-notes).
  The client codec driver remains a deviation tracked by roadmap item 11.2.4,
  so item 2.2.1 and its dependent items 2.2.2 and 2.2.3 stay open.
- [ ] 2.2.2. Remove core `Vec<u8>` frame bridges that exist only because the
  actor and codec layers were previously misaligned. Requires 2.2.1.
  - [ ] Move `CorrelatableFrame for Vec<u8>` out of the core runtime once the
    replacement path is proven, keeping it only where the rollout policy says
    it still belongs.
- [ ] 2.2.3. Add allocation- and pointer-reuse regressions for the internal
  boundary. Requires 2.2.1.
  - [ ] Cover the default codec path.
  - [ ] Cover at least one codec whose frame stores payload bytes directly.

## 3. Public API migration

### 3.1. Move packet and middleware APIs off owned `Vec<u8>`

- [ ] 3.1.1. Update `PacketParts`, `Envelope`, and `Packet` consumers to the
  selected byte surface. Requires 2.1.2.
  - [ ] Preserve developer-facing ergonomics for payload inspection and
    reconstruction.
- [ ] 3.1.2. Replace the middleware request and response wrappers with the new
  editing model. Requires 1.1.1 and 2.1.2.
  - [ ] Port the current `frame()`, `frame_mut()`, and `into_inner()` workflows
    to their zero-copy equivalents.
  - [ ] Update middleware tests to prove read-only paths stay zero-copy and
    mutation paths copy only on demand.
- [ ] 3.1.3. Update server-side examples and behavioural tests that currently
  teach `Vec<u8>` mutation. Requires 3.1.2.
  - [ ] Cover packet rewriting, response rewriting, and correlation-preserving
    middleware flows.

### 3.2. Move client-facing byte APIs off owned `Vec<u8>`

- [ ] 3.2.1. Replace the `before_send` hook contract with the approved
  edit-on-demand surface. Requires 1.1.1.
  - [ ] Keep hook behaviour observable in tracing and tests.
- [ ] 3.2.2. Migrate all serializer encode contracts and callers to
  `PayloadBytes` in one breaking change. Requires 1.1.1 and 1.1.2.
  - Design complete for issue
    [#538](https://github.com/leynos/wireframe/issues/538);
    implementation remains open. Follow EP-M1 and EP-M2 in the
    [plan](execplans/issue-538-plan-zero-copy-serializer-output-migration.md).
  - Deliver direct Bincode/Serde writer output, finite vector conversions,
    no-hook client and server hand-offs, and downstream migration examples.
  - Success: pointer-sharing and wire-equivalence regressions pass, as does the
    default/Serde feature end-to-end matrix. Hook signatures and public
    testing-helper results stay unchanged. Accept the ADR 009 amendment first.
  - Proposed 2026-10-20: accepting the ADR 009 amendment must also revise the
    checked-off item 1.1.2 requirements for `serialize_to_vec` and deprecation
    attributes. Until then, both the accepted policy and this proposal remain
    visible, and implementation stays gated.
  - This delivers the serializer portion of 2.1.1; packet storage remains
    open under 2.1.2, and hook editing under 3.2.1.
- [ ] 3.2.3. Re-evaluate client preamble leftovers against the chosen public
  byte model. Requires 1.1.1.
  - [ ] Keep the existing `Vec<u8>` replay path only if the approved API
    direction still makes that the least surprising compatibility boundary.
  - [ ] Success criteria: the preamble policy is either explicitly retained and
    documented, or migrated consistently with the rest of the client surface.

## 4. Validation, ecosystem updates, and documentation

### 4.1. Remove stale teaching and compatibility drift

- [ ] 4.1.1. Update `wireframe_testing`, examples, and design documents to stop
  treating `Vec<u8>` as the default frame shape. Requires 3.1.3 and 3.2.2.
  - [ ] Leave only the compatibility examples that the rollout policy still
    promises.
- [ ] 4.1.2. Publish the migration guide and breaking-change summary. Requires
  1.2.3 and 3.2.3.
  - [ ] Include before-and-after code for middleware, hooks, serializers, and
    custom codecs.
  - [ ] Include a short decision summary for why the public surface changed.
- [ ] 4.1.3. Close or supersede ADRs 008 through 010 once implementation and
  documentation match the approved design. Requires 4.1.2.

### 4.2. Validate the final performance and correctness story

- [ ] 4.2.1. Run the benchmark suite and compare against the thresholds from
  1.2.2. Requires 3.2.2.
  - [ ] Record the results in a committed benchmark note or release document.
- [ ] 4.2.2. Run targeted downstream canaries. Requires 4.1.2.
  - [ ] Compile and test representative middleware, hook, and custom codec
    examples against the release candidate.
  - [ ] Success criteria: downstream breakage is either fixed or called out in
    the migration guide with a documented workaround.

## 5. Release rollout

### 5.1. Prepare the breaking release

- [ ] 5.1.1. Finalize the versioning plan for the public API break. Requires
  1.1.2 and 4.2.2.
  - [ ] Decide whether the change ships as the next major release or a pre-1.0
    point release under the project's semver policy.
- [ ] 5.1.2. Publish release notes, changelog entries, and upgrade guidance.
  Requires 4.1.2.
  - [ ] Call out the removed `Vec<u8>` contracts, the new zero-copy defaults,
    and any finite compatibility helpers.
- [ ] 5.1.3. Capture post-release follow-up work. Requires 5.1.2.
  - [ ] List any compatibility helpers scheduled for later removal.
  - [ ] List any deferred areas that intentionally remained on `Vec<u8>`.
