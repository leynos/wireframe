# 11.2.1 Align the remaining actor and codec-driver boundary with ADR 010

This ExecPlan (execution plan) is a living document. The sections `Constraints`,
`Tolerances`, `Risks`, `Progress`, `Surprises & discoveries`, `Decision log`,
`Outcomes & retrospective`, `Conformance basis`, and `Verification plan` must
be kept up to date as work proceeds.

Status: DRAFT (expert review in progress; awaiting owner scope decision and
approval)

Branch: `11-2-1-zero-copy-actor-and-codec-driver-boundary`

Roadmap item: `11.2.1` in `docs/roadmap.md`.

## Purpose / big picture

Wireframe is a Rust framework for implementing clients and servers for binary
wire protocols that a peer has already specified. Two runtime parts matter
here. The *connection actor* (`ConnectionActor` in `src/connection/mod.rs`) is
the per-connection task that decides which outbound item is written next:
replies, pushes, streamed frames, terminators. The *codec driver* is the code
that owns the framed socket and turns a packet into a transport frame: it
serializes the packet, calls `FrameCodec::wrap_payload`, runs the `before_send`
hook, and writes. A *transport frame* is the value a codec's encoder accepts
(`bytes::Bytes` for the default length-delimited codec). A *`Vec<u8>` bridge*
is any place where the runtime needs a byte vector, or a trait implemented for
`Vec<u8>`, only because two layers were not aligned.

[ADR 010](../adrs/adr-0010-transport-frame-boundary-for-the-zero-copy-migration.md)
decided that the actor stays packet-oriented and the codec driver is the only
owner of transport-frame emission. Roadmap item 11.2.1 implements that decision
"so zero-copy transport framing does not depend on `Vec<u8>` bridges".

Reconnaissance for this plan found that most of that boundary has already
landed through other work, and that no document says what remains. The server's
prepared actor is `ConnectionActor<Envelope, ErasedProtocolError, F::Frame>`,
its sink (`ActorFrameSink` in `src/app/codec_driver/outbound.rs`) applies
fragmentation, serialization, `wrap_payload`, and `before_send` in one fixed
order, and the `before_send` gap that ADR 010 first assigned to this item was
closed by the ADR's addenda of 2026-11-02 and 2026-11-03. This plan therefore
does not rebuild the boundary. It proposes the residual work that still
separates the tree from the ADR:

1. Transport framing has no single typed entry. The call that produces a
   transport frame, `FrameCodec::wrap_payload`, is reached from five production
   functions, four of them in the client, and the client's framing entry
   `write_frame` takes `Vec<u8>`. ADR 010 states that the sole production
   caller is `src/app/outbound_encoding.rs`; that statement is not true of the
   current tree.
2. Nothing demonstrates that the production actor and driver work without the
   `Vec<u8>` frame bridges (`CorrelatableFrame for Vec<u8>` and
   `Packet for Vec<u8>`), which roadmap item 11.2.2 must remove "once the
   replacement boundary is covered".
3. The boundary's consumer contracts (framing, order, hook stage, failure
   behaviour, cleanup) are covered by in-memory tests, but not by one
   real-socket suite that pins the wire bytes across the boundary for the
   default codec and a protocol-native codec.

After this change a maintainer can observe three things. First, one
crate-private function is the only production caller of
`FrameCodec::wrap_payload`, it accepts `bytes::Bytes`, and every server and
client emission path reaches the socket through it. Second, the production
library compiles with both `Vec<u8>` frame-bridge implementations deleted (a
recorded one-off experiment, reverted afterwards). Third, a real-socket test
suite and a behavioural feature show byte-identical wire output, unchanged
ordering, unchanged typed errors, and unchanged cleanup before and after the
change.

No public API changes. No wire byte changes. No copy is added or removed: the
remaining copies belong to other roadmap items and are listed under
`Constraints` so that nobody mistakes this item for their removal.

This plan is a proposal. The owner must choose the scope option in decision
`D1` before implementation starts.

## Constraints

- Public signatures stay unchanged. This includes `FrameCodec`, `Serializer`,
  `EncodeWith`, `Envelope`, `PacketParts`, `Packet`, `CorrelatableFrame`,
  `ConnectionActor::new`, the client hook types,
  `MultiplexHandle::call_payload` and every `send_response*` helper. The crate
  is at `0.4.0-alpha1`; the constraint comes from roadmap sequencing (public
  changes belong to phase 12), not from a compatibility promise.
- Wire bytes stay identical for every codec, with and without fragmentation.
- Consumer contracts are preserved exactly: `max_frame_length` enforcement,
  per-connection frame order, reply-then-follow-up order, terminator before
  `on_command_end`, `before_send` exactly once per emitted packet on the
  codec-wrapped frame, push priority and fairness, back-pressure, graceful and
  immediate close, teardown exactly once, and the typed errors `SendError`,
  `PushError`, `CodecError`, `ClientError::PartialWrite`,
  `ClientError::HookRejected`. The sources are `docs/users-guide.md` and the
  "Actor and codec-driver boundary" section of `docs/developers-guide.md`.
- The following are owned by other roadmap items and must not be changed here:
  - The serializer materialization (`Serializer::serialize` returning
    `Vec<u8>`) and the `bytes_from_vec` hand-off: item 11.1.2, issue
    [538](https://github.com/leynos/wireframe/issues/538), ADR 0030.
  - The copied-byte recorder sites in `src/benchmark_counters.rs` and their
    call sites: item 11.1.2 moves them. This plan must leave every recorded
    count unchanged.
  - `Envelope` payload storage, the `reply_bytes.to_vec()` copy in
    `forward_service_response` (`src/app/frame_handling/response.rs`), the
    inbound `parse_envelope` copy, and the client fragmentation round trip in
    `send_fragmented`: items 11.1.1 and 12.1.1.
  - Channels, the dead-letter queue sender and replay buffers: item 11.1.3.
  - Removing or moving `CorrelatableFrame for Vec<u8>`: items 11.2.2 and
    14.1.3. This plan only proves that production does not need it.
  - Allocation and pointer-reuse regression suites and the durable guard
    against new non-driver `wrap_payload` callers: item 11.2.3.
  - Client `BeforeSendHook` (`Fn(&mut Vec<u8>)`) and preamble leftovers: items
    12.2.1 and 12.2.2.
- No new trait is added (ADR 010 rejects a "serializable packet" trait and a
  bridging abstraction). No compatibility shim, alias, or dual implementation
  is added.
- `unsafe` is forbidden (`unsafe_code = "forbid"`). No new dependency. `insta`
  is not a dependency of this workspace and is not added.
- Each code file stays at or below 400 lines. Near-limit files at the base
  revision: `src/connection/mod.rs` 396, `src/app/inbound_handler/core.rs` 390,
  `src/app/codec_driver/outbound.rs` 385, `src/client/multiplex/handle.rs` 380.
  Do not add lines to these without first checking the count.
- Lint rules that shape new code: `too-many-arguments-threshold = 4`,
  `too-many-lines-threshold = 70`, cognitive complexity 9, `expect_used` and
  `unwrap_used` denied outside tests, `missing_docs_in_private_items` denied,
  every module begins with a `//!` comment.
- Accepted ADR sections are not rewritten. Record changes as dated addenda that
  name each superseded statement.
- Completed ExecPlans are historical and stay untouched, including
  `docs/execplans/10-1-3-approve-actor-and-codec-driver-boundary.md`, which
  still describes the closed hook gap as open.
- The roadmap checkbox for 11.2.1 stays unchecked until `EP-M4` evidence is
  complete.
- Implementation begins only after the owner approves this plan and decides
  `D1`.

## Tolerances (exception triggers)

The comparison base is the commit at which the owner approves this plan
(`BASE`). Count churn (additions plus deletions) with new files staged:

```bash
git add -A
git diff --cached --numstat BASE -- . ':(exclude)docs/execplans'
```

ExecPlan files are excluded from every count, including this file. Classify by
purpose: Rust under `src/`, `tests/`, `wireframe_testing/`, `crates/`,
`benches/`, `examples/` and `.feature` files are code; `Cargo.toml`,
`Cargo.lock`, `Makefile`, `.github/`, `clippy.toml`, `dylint.toml` and
`typos.local.toml` are configuration; Markdown outside `docs/execplans` is
documentation. A generated `typos.toml` change is excluded and belongs in a
separate base pull request.

- Code: 1,500 lines of churn. Estimate: 250 production (the seam, three client
  call sites, one server call site, module documentation), 1,000 tests (TCP
  suite, behavioural feature with steps and world, property tests, seam unit
  tests), 250 contingency.
- Configuration: 12 lines of churn (a `[[test]]` entry if the new integration
  test needs `required-features`; nothing else is expected).
- Documentation: 320 lines of churn (ADR 010 addendum 90, developers' guide
  90, inventory and migration roadmap 40, roadmap 10, contingency 90).
- Files: 24 non-ExecPlan files.
- Interface: any public signature change, any new public item, or any change
  to a `tested-example` fence in a published guide.
- Dependencies: any new dependency or feature flag.
- Architecture: any need to change `ConnectionActor` bounds, the `FrameSink`
  or `PushSink` traits, the order of stages in `send_envelope`, or the location
  of a copied-byte recorder.
- Evidence: any recorded copied-byte count, allocation invariant, or pinned
  wire fixture that changes.
- Iterations: a focused test still failing after three fix attempts.
- Time: a milestone exceeding one working day of agent time, excluding queue
  time in shared compile admission.
- Ambiguity: any finding that a fifth production emission path exists, or that
  one of the four client sites cannot reach the seam without a public change.

Categories are enforced independently. Reaching any limit sets the status to
`BLOCKED`, with options recorded in `Decision log`, until the owner decides.

The test share is deliberately large. The only comparable plan with a recorded
budget revision is
`docs/execplans/10-2-2-record-benchmark-acceptance-thresholds.md`, whose code
budget rose from 800 to 1,800 net lines (1,879 measured, accepted by the owner
on 2026-12-14) because "the verification the plan required was larger than
estimated"; its documentation and configuration budgets held. That is missed
scope in verification, not approved scope growth, so this plan sizes tests at
four times production code from the start. The plans for 10.1.2, 10.1.3, issue
287 and issue 538 record no numeric revision.

## Risks

- Risk: the owner intended a larger change (for example a private
  `Bytes`-backed packet flowing through the actor). Severity: high. Likelihood:
  medium. Mitigation: decision `D1` lists the options and their overlap with
  11.1.1 and 12.1.1; nothing starts before the owner chooses.
- Risk: item 11.1.2 (issue 538, plan in DRAFT) rewrites `encode_message_frame`
  in `src/app/outbound_encoding.rs`, the same function this plan edits by one
  line. Severity: medium. Likelihood: high. Mitigation: this plan's edit there
  is a single call replacement; whichever lands second rebases and re-runs the
  seam inventory command in `EP-M4`.
- Risk: item 11.1.1 (plan in DRAFT, pull request 1109) rewrites the client's
  `send_fragmented` and the callers of `write_frame`. Severity: medium.
  Likelihood: high. Mitigation: this plan changes only the final framing call
  and the parameter type of `write_frame`; record the merge order in
  `Decision log` and re-run the client TCP cases after any rebase.
- Risk: pull requests
  [1130](https://github.com/leynos/wireframe/pull/1130) and
  [1135](https://github.com/leynos/wireframe/pull/1135) are open and propose
  ADR 0033, which amends ADR 010 for native protocols ("Already encoded native
  frames pass once to the writer") and takes ADR number 0033. Severity: low.
  Likelihood: high. Mitigation: the seam covers only the packet path and leaves
  the already-native path (`send_native_frame`, pushes) untouched, which is
  what the proposed amendment keeps. If they merge first, rebase, re-read the
  amended ADR 010 and roadmap, and renumber any new ADR.
- Risk: moving the `Vec<u8>` to `Bytes` conversion out of `write_frame`
  changes when `benchmark_counters::bytes_from_vec` runs relative to the span,
  or how often. Severity: medium. Likelihood: low. Mitigation: the conversion
  stays one call per frame on the same path; `tests/client_send_counters.rs` and
  `make test-feature-gate` must stay green unchanged.
- Risk: a wire-equality test passes while a copy has been added. Severity:
  medium. Likelihood: low. Mitigation: one storage-identity witness per changed
  hand-off (`INV-storage`), with a seeded-fault control.
- Risk: TCP tests are timing-sensitive on a saturated host. Severity: low.
  Likelihood: medium. Mitigation: read complete frames with bounded waits of
  `EVENT_TIMEOUT` (5 s) from `tests/common/server_harness.rs`; never infer
  message boundaries from read sizes; never sleep to order events.
- Risk: the one-line seam is judged pointless indirection at review. Severity:
  low. Likelihood: medium. Mitigation: `D2` records the alternative (an
  allow-list of call sites with no function) and why the function was chosen;
  the owner can select the alternative without changing the tests.

## Progress

- [x] (2026-12-23 20:05Z) Confirmed task, branch and base. Branch renamed from
  `session/2d97cf7a`; base is `origin/main` at `3965f0f8`; no remote branch of
  this name existed.
- [x] (2026-12-23 21:10Z) Reconnaissance by four Wyvern scouts and direct
  CodeGraph checks: code map, design documents, validation tooling, consumer
  contracts.
- [x] (2026-12-23 21:40Z) Draft written.
- [ ] Expert design review applied; see `Decision log` `D8`.
- [ ] Owner decides `D1` and approves the plan.
- [ ] `EP-M1` Characterize the boundary and prove bridge independence.
- [ ] `EP-M2` Introduce the transport-framing seam on the server.
- [ ] `EP-M3` Route every client emission path through the seam.
- [ ] `EP-M4` Documentation and delivery closure.

## Surprises & discoveries

- Observation: the `before_send` gap that ADR 010 assigned to 11.2.1 is
  already closed. Evidence: ADR 010 addenda of 2026-11-02 and 2026-11-03;
  `ActorFrameSink::send_frame` in `src/app/codec_driver/outbound.rs`. Impact:
  that work is not repeated; the plan covers only the residual.
- Observation: ADR 010's "sole production `wrap_payload` caller" inventory is
  wrong for the current tree. Evidence: CodeGraph pattern search for
  `wrap_payload\(` finds `encode_message_frame`
  (`src/app/outbound_encoding.rs`), `write_frame`
  (`src/client/send_pipeline.rs`), `emit_stream_frame`
  (`src/client/send_streaming/core.rs`), and `call_payload` and
  `call_payload_inner` (`src/client/multiplex/handle.rs`). Impact: the client
  is in scope under the recommended option, and the 11.2.3 guard cannot be
  written until the boundary is restated.
- Observation: the actor has two frame parameters. `F` carries
  `FrameLike + CorrelatableFrame + Packet` and is `Envelope` in production; `P`
  is the push-queue item, bounded only by `FrameLike`, and is `F::Frame` in
  production. Evidence: `src/connection/mod.rs` and
  `src/app/inbound_handler/actor.rs`. Impact: codec frames already reach the
  actor without packet bounds, so no actor change is needed.
- Observation: server pushes and stream terminators are already codec frames
  when they reach the driver (`PushSink::send_push`, `send_native_frame`).
  Impact: the model distinguishes a packet path from an already-native path.
- Observation: `Packet for Vec<u8>` is not strictly test-only. Its module is
  compiled under `any(test, feature = "test-support")`
  (`src/connection/mod.rs`). Impact: the bridge-independence experiment builds
  the library without `test-support`.
- Observation: `emit_stream_frame` converts with `Bytes::from` and so bypasses
  the counted hand-off that `write_frame` uses. Impact: left unchanged here
  because recorder placement belongs to 11.1.2; reported to the owner under
  `D5`.
- Observation: `make kani`, `make kani-full` and `make verus` are stubs that
  print `FORMAL-SKIP` and exit 0. No Kani harness, Verus proof, or `verus/`
  directory exists. Evidence: `Makefile` and the "Formal verification tooling"
  section of `docs/developers-guide.md`. Impact: those targets cannot be
  counted as evidence.
- Observation: ADR 010 says it is "Amended by ADR-0030", while ADR 0030 is
  still Proposed on `main`; pull request 1135 records its acceptance. Impact:
  none on this plan's design; noted for the owner.
- Observation: ADR 010's 2026-11-20 addendum assigns the inbound
  `parse_envelope` copy to item 11.1.1, but the 11.1.1 draft plan excludes
  inbound conversion. Impact: out of scope here; reported under `D5`.

## Decision log

- D1. Decision required from the owner: the scope of 11.2.1.
  Option A, residual alignment (recommended): one typed transport-framing seam
  for server and client, bridge-independence evidence, real-socket and
  behavioural coverage, ADR 010 addendum. Milestones `EP-M1` to `EP-M4`. Option
  B, evidence-only closure: `EP-M1` and `EP-M4` without the seam; the ADR
  addendum lists five production call sites as the boundary. Cheaper, but item
  11.2.3's guard then needs a five-entry allow-list spread over four files, and
  the client's framing entry still takes `Vec<u8>`. Option C, private
  `Bytes`-backed packet through the actor: removes the `reply_bytes.to_vec()`
  copy, but needs an `EncodeWith<S>` implementation for a type users cannot
  name, for every custom serializer, and duplicates items 11.1.1 and 12.1.1.
  Not recommended. Rationale for A: it is the smallest change that makes ADR
  010's "only component that owns transport frame emission" true and checkable,
  and it gives 11.1.2 and 11.2.3 a fixed target. Date/Author: 2026-12-23,
  planning agent; awaiting owner.
- D2. Decision: the seam is a crate-private free function, not a type or a
  trait. Rationale: ADR 010 rejects new bridging abstractions; a function has
  no state to keep consistent and adds no generic parameters to the driver.
  Rejected: an emitter type owning sink and codec (would force a rewrite of
  `OutboundTransport` and `WireframeClient` fields for no behavioural gain),
  and an allow-list with no function (leaves five call sites to audit).
  Date/Author: 2026-12-23, planning agent.
- D3. Decision: no Verus proof, no Kani harness, no new Stateright or Loom
  model. Rationale and reconsideration triggers are in
  `Formal verification decision`. Date/Author: 2026-12-23, planning agent.
- D4. Decision: no `insta` snapshots. Rationale: the change produces no
  multi-variant rendered output; wire bytes are compared exactly against
  hand-built expectations, which is stricter than a snapshot and needs no new
  dependency. Date/Author: 2026-12-23, planning agent.
- D5. Decision: report, do not fix, three adjacent findings: the uncounted
  `Bytes::from` in `emit_stream_frame`, the unowned inbound `parse_envelope`
  copy, and the stale 10.1.3 plan. Rationale: each belongs to another item or
  is a historical record. Date/Author: 2026-12-23, planning agent.
- D6. Decision: the durable guard against new `wrap_payload` callers stays in
  item 11.2.3. `EP-M4` records a one-off inventory instead. Rationale: the
  roadmap and ADR 010 assign the guard to 11.2.3. The owner may pull it
  forward; that would be a scope change to this plan. Date/Author: 2026-12-23,
  planning agent.
- D7. Decision: design changes are recorded as a dated addendum to ADR 010 and
  in the developers' guide, not in a new ADR. Rationale: the decision (Option B
  of ADR 010) is unchanged; only its inventory and its named seam are new. If
  the owner prefers a new ADR, use the next free number at that time (0033 is
  claimed by pull request 1130). Date/Author: 2026-12-23, planning agent.
- D8. Decision: revisions from the expert design review (six lenses:
  structure, alternatives, scaling and cost, contracts, failure modes,
  long-term viability). Applied: the bridge-independence experiment is
  specified as a scratch commit that is reverted rather than as edits to the
  working tree; the seam lives in `src/codec/` so the client does not import
  from `src/app/`; `EP-M1` is valid under every `D1` option; a storage-identity
  witness is required per changed hand-off so wire equality alone cannot hide a
  copy; the loom-configuration check is added because the seam compiles under
  `cfg(loom)`; fault controls are listed per obligation. Rejected: pulling the
  11.2.3 guard forward (see `D6`). Date/Author: 2026-12-23, planning agent and
  review panel.

## Outcomes & retrospective

Planning only. No runtime change, measurement, or proof result is claimed.

## Context and orientation

The inspected base revision is `origin/main` at
`3965f0f88632b8430cd203acaae5b5c721d5285a`. Line numbers below are for that
revision; relocate symbols with CodeGraph (`codegraph_symbol_search`) by name.

Start with `docs/contents.md` and `docs/repository-layout.md`. The live
description of this boundary is the "Actor and codec-driver boundary" section of
`docs/developers-guide.md`; there is no separate component architecture
document, so that section is where internal interfaces are recorded.

### Server outbound path

A handler reply becomes an `Envelope` (`src/app/envelope.rs`; public; payload
`Vec<u8>`). `drive_through_actor` (`src/app/frame_handling/response_drive.rs`)
installs the response on the prepared actor and gives it an `ActorFrameSink`
(`src/app/codec_driver/outbound.rs`). For each envelope,
`ActorFrameSink::send_frame` calls `FramePipeline::process`
(`src/app/codec_driver/mod.rs`), which fragments and buffers envelopes, then
`flush_pipeline_output`, then `send_envelope` once per buffered envelope.
`send_envelope` performs, in this order: `encode_message_frame` (serialize, then
`wrap_payload`), `FramePipeline::before_send_frame`, the reply-deadline check,
and `sink.send`. `encode_message_frame` (`src/app/outbound_encoding.rs`) is:

```rust
let bytes = serializer.serialize(msg).map_err(SendError::Serialize)?;
crate::benchmark_counters::record_serialized(bytes.len());
let frame = codec.wrap_payload(crate::benchmark_counters::bytes_from_vec(bytes));
```

It has three production callers: `send_envelope` and the public direct helpers
`send_response` and `send_response_framed_with_codec`
(`src/app/outbound_response.rs`), which bypass hooks by design. The third
helper, `send_response_framed`, deliberately does not wrap.

Pushes (`PushSink::send_push`) and stream terminators (`send_native_frame`)
arrive as `F::Frame` and are written without serialization or wrapping.

Framing is built per connection in `src/app/inbound_handler/framing.rs` as a
separate `FramedRead` and `FramedWrite`.

### Server inbound path

`FramedRead` yields `F::Frame`. `decode_and_assemble`
(`src/app/inbound_handler/core.rs`) borrows `F::frame_payload(frame)` as
`&[u8]` and `parse_envelope` (`src/app/inbound_handler/dispatch.rs`)
deserializes it. No `Vec<u8>` bridge sits between the codec and the actor on
this path; the copy is the deserialization itself, which this plan does not
touch.

### Client outbound paths

`WireframeClient` has no actor. Its emission sites are:

- `write_frame(bytes: Vec<u8>, span_for_frame)` in
  `src/client/send_pipeline.rs`, reached from `send_unfragmented` after the
  outbound hooks ran on `&mut Vec<u8>`. It converts with `bytes_from_vec`,
  wraps, and sends inside a span.
- `emit_stream_frame` in `src/client/send_streaming/core.rs`, which builds
  header plus chunk in a `Vec<u8>`, runs hooks, converts with `Bytes::from`,
  wraps, and sends.
- `MultiplexHandle::call_payload` (public, takes `Bytes`) and
  `call_payload_inner` in `src/client/multiplex/handle.rs`, which wrap and hand
  the frame to the multiplex driver task.

The client codec is `ClientCodecConfig` (`src/client/codec_config.rs`) with
`Frame = BytesMut`; its `wrap_payload` is `BytesMut::from(Bytes)`.

### The bridges

`impl CorrelatableFrame for Vec<u8>` is public and unconditional in
`src/correlation.rs`. `impl Packet for Vec<u8>` is in
`src/connection/test_support.rs`, compiled under
`any(test, feature = "test-support")`. Six Rust files instantiate
`ConnectionActor<Vec<u8>>` or `PushQueues::<Vec<u8>>`; inside `src/` they are
`src/push/queues/tests.rs` (a test) and `src/push/queues/builder.rs` (a
documentation example).

### Existing evidence and tooling

Frameworks at the base revision: `rstest` 0.29.0, `rstest-bdd` 0.6.0,
`googletest` 0.14.3, `pretty_assertions` 1.4.1, `proptest` 1.7.0, `mockall`
0.15.0, `trybuild` 1, `criterion` 0.8.2; `bytes` locked at 1.12.2 and
`tokio-util` at 0.7.20.

- Real-socket harness: `tests/common/server_harness.rs` (`spawn_server`,
  `read_frame`, `stop`, `EVENT_TIMEOUT`).
- Behavioural tests: features in `tests/features/`, bindings in
  `tests/scenarios/`, steps in `tests/steps/`, worlds in `tests/fixtures/`,
  registered through `tests/bdd/mod.rs`. The smallest worked example is
  `zero_copy_baseline` (one file in each directory plus a `pub mod` line in
  `tests/fixtures/mod.rs`). Run with `make test-bdd`.
- Driver tests: `src/app/codec_driver_tests/` (fragmentation and growth
  properties, second-fragment failure, send-outcome metrics).
- Pointer witnesses: `src/codec/tests/mod.rs`
  (`length_delimited_wrap_payload_reuses_bytes`),
  `src/client/tests/frame_codec.rs`
  (`default_codec_wraps_an_owned_payload_without_copying`),
  `src/app/frame_handling/response_pointer_tests.rs`.
- Copied-byte and allocation suites: `wireframe_testing/tests/copied_bytes.rs`
  and `wireframe_testing/tests/pipeline_allocation_invariants/`;
  `tests/client_send_counters.rs`; `make test-feature-gate`.
- Model checking that runs: Stateright in `crates/wireframe-verification`
  (`make test-verification`) and Loom in `crates/wireframe-loom`
  (`make test-loom`, scheduled). Neither is in the pull-request workflow.
- Gates: `make check-fmt`, `make lint`, `make test`, `make test-doc`,
  `make markdownlint` (includes `make spelling`), `make nixie`,
  `make check-loom-warnings`.

### Signposts

Documents: `docs/developers-guide.md` (boundary section, "Tested user-facing
examples", "Formal verification tooling"), `docs/users-guide.md` (codecs,
protocol hooks, pushes, closing, codec recovery),
`docs/generic-message-fragmentation-and-re-assembly-design.md` (outbound order
is serializer, fragmentation, codec framing),
`docs/multi-packet-and-streaming-responses-design.md` (terminator and
`on_command_end`),
`docs/hardening-wireframe-a-guide-to-production-resilience.md` (failure and
shutdown behaviour),
`docs/the-road-to-wireframe-1-0-feature-set-philosophy-and-capability-maturity.md`
(limit claims to demonstrated capabilities), `docs/rstest-bdd-users-guide.md`,
`docs/rust-testing-with-rstest-fixtures.md`, `docs/rust-doctest-dry-guide.md`,
`docs/frame-vec-u8-inventory.md`,
`docs/zero-copy-frame-and-payload-migration-roadmap.md` and
`docs/documentation-style-guide.md`.

Skills: `execplans` (this document), `codegraph-mcp` (all code navigation),
`rust-router` then `rust-async-and-concurrency` and `rust-unit-testing`,
`proptest`, `rust-verification`, `kani` and `verus` (for the reassessment
triggers only), `firecrawl-mcp` (external gaps), `commit-message`,
`pr-creation`. All four requested skills (`kani`, `rust-router`, `verus`,
`codegraph-mcp`) loaded during planning; no fallback was needed. The
borrow-checker posture was not established because the design needs no
borrow-sensitive workaround.

The related draft plan for item 11.1.1 is on branch
`11-1-1-convert-internal-packet-payload-storage` (pull request 1109). It
changes how the client fragments a decoded envelope and explicitly leaves "11.2
actor and codec bridges and allocation gates" to this item.

## Conformance basis

No separate terms of reference were supplied for this item;
`docs/terms-of-reference.md` at the base revision sets the project identity.
Upstream artefacts, all read at base revision `3965f0f8`:

- `docs/roadmap.md` items 10.1.3 (checked), 11.2.1, 11.2.2, 11.2.3.
- ADR 010, Accepted 2026-06-22, with addenda of 2026-11-02, 2026-11-03,
  2026-11-20 and the amendment by ADR 0030. The addenda supersede the body's
  hook-gap wording.
- ADR 008 and ADR 009 (byte container and rollout), ADR 011 and ADR 012
  (ownership), ADR 0030 (Proposed on `main`).
- `docs/zero-copy-frame-and-payload-migration-roadmap.md` item 2.2.1.
- `docs/frame-vec-u8-inventory.md`, "Resolved direction for epic 284".

Requirements derived from them:

- `REQ-actor-packet`: the actor reasons about packet-shaped values, not
  transport buffers (ADR 010, Decision Outcome). Already satisfied; must stay
  so.
- `REQ-sole-emitter`: the codec driver is the only component that owns
  transport-frame emission, and non-driver production `wrap_payload` callers
  are removed or relocated into the boundary (ADR 010, Decision Outcome and
  Traceability).
- `REQ-no-hidden-copy`: the default codec path does not regain a hidden copy
  between actor output and frame emission (migration roadmap 2.2.1).
- `REQ-explicit-stages`: correlation, fragmentation and hook behaviour stay
  explicit and at their intended stage (migration roadmap 2.2.1; ADR 010 Phase
  3).
- `REQ-bridge-free`: zero-copy transport framing does not depend on `Vec<u8>`
  bridges (roadmap 11.2.1), so that 11.2.2 can remove them.
- `REQ-no-shim`: no public actor-boundary compatibility shim and no new
  bridging trait (ADR 010, Resolved Decisions).

Observed gaps:

- `GAP-emitters`: five production `wrap_payload` call sites in four files.
- `GAP-client-vec-entry`: the client's framing entry takes `Vec<u8>`.
- `GAP-bridge-proof`: no evidence that production compiles without the
  bridges.
- `GAP-socket-evidence`: no real-socket suite pinning the boundary.
- `GAP-adr-inventory`: ADR 010's call-site inventory is inaccurate.

Trace:

```plaintext
REQ-sole-emitter   -> GAP-emitters         -> EP-M2, EP-M3 -> EV-seam-inventory
REQ-bridge-free    -> GAP-client-vec-entry -> EP-M3        -> EV-client-seam-signature
REQ-bridge-free    -> GAP-bridge-proof     -> EP-M1        -> EV-bridge-independence
REQ-no-hidden-copy -> INV-storage          -> EP-M2, EP-M3 -> EV-storage-witness
REQ-explicit-stages-> GAP-socket-evidence  -> EP-M1        -> EV-tcp-suite, EV-bdd
REQ-actor-packet   -> (preserved)          -> EP-M1        -> EV-bridge-independence
REQ-no-shim        -> (preserved)          -> EP-M4        -> EV-public-api-diff
REQ-sole-emitter   -> GAP-adr-inventory    -> EP-M4        -> ADR 010 addendum
```

## Verification plan

### Abstract model

A *payload* `p` is a finite octet sequence held in a `Bytes` handle. For a
non-empty payload, its *storage* `σ(p)` is the pair (start address, length).

A *codec* `c` supplies `wrap_c : Bytes → Frame`, `payload_c : Frame → octets`
and `enc_c : Frame → octets ∪ {error}`, the wire encoding.

A connection's *emission trace* is the sequence of frames handed to the write
sink. Every frame has one of two provenances. A *packet-path* frame is produced
from an envelope by serializing it to a payload and then framing that payload.
An *already-native* frame was supplied as a codec frame (a push, a stream
terminator, a protocol frame) and is written as given.

The *seam* is the function `Seam_c(p) = wrap_c(p)`. It is the only place where
a payload becomes a frame.

Preconditions: `c` satisfies the codec contract `AXIOM-codec` below. A
malformed or oversized payload is not rejected by the seam; rejection happens
where it does today, in the encoder (`max_frame_length`) or at push admission
(`PushError::FrameTooLarge`), and the model requires those outcomes to be
unchanged.

### Invariants and lemmas

- `INV-sole-seam` (for `REQ-sole-emitter`): in production code, `wrap_c` is
  called only inside `Seam`, and every packet-path frame in an emission trace
  results from exactly one `Seam` call.
- `INV-payload` (for `REQ-explicit-stages`): for every payload `p` and codec
  `c`, `payload_c(Seam_c(p)) = p`, and `enc_c(Seam_c(p))` equals the wire bytes
  emitted before this change for the same `p`.
- `INV-storage` (for `REQ-no-hidden-copy`): for the default server codec and
  the default client codec, and non-empty `p` held by a single owner,
  `σ(payload_c(Seam_c(p))) = σ(p)`. No claim is made for empty payloads or
  shared owners.
- `INV-stage-order` (for `REQ-explicit-stages`): for each packet-path frame the
  order is fragmentation, serialization, `Seam`, `before_send`, deadline check,
  write; the hook observes the wrapped frame exactly once.
- `INV-trace-order` (for the ordering contracts): the wire order equals the
  order of sink sends; the `k` frames of one fragmented packet are contiguous
  and in index order; no push appears inside another frame's bytes.
- `INV-failure` (for the typed-error and cleanup contracts): if serialization
  fails, no `Seam` call and no write happen for that envelope and the error is
  `SendError::Serialize` (server) or the existing client variant; if the write
  of fragment `j` fails, no fragment after `j` is written and the reported
  error is unchanged; teardown runs once.
- `INV-bridge-free` (for `REQ-bridge-free`): the library, built without
  `test-support`, compiles with `impl CorrelatableFrame for Vec<u8>` deleted;
  the seam's signature mentions no `Vec<u8>`.
- `INV-counters` (constraint): every copied-byte count and allocation invariant
  recorded before the change is recorded identically after it.

Candidate lemmas. These are hypotheses about how the argument decomposes;
implementation may show that some are unnecessary or need splitting.

- `L-refine`: each rewritten call site computes the same frame as before,
  because it replaces `c.wrap_payload(x)` with `Seam_c(x)` for the same `x`.
  This is an equational step, not a property needing search.
- `L-provenance`: every `sink.send` in the server driver and every
  `framed.send` in the client is reached either from a `Seam` call or from an
  already-native entry point. This is a call-graph fact.
- `L-client-conversion`: moving the `Vec<u8>` to `Bytes` conversion from
  inside `write_frame` to its caller preserves the count and order of
  `bytes_from_vec` calls per frame.

### Axioms (trusted, not verified here)

- `AXIOM-codec`: a `FrameCodec` implementation satisfies
  `frame_payload(wrap_payload(p)) == p`. Source: the trait's documentation in
  `src/codec/mod.rs`. Boundary: the seam. Exercised, not assumed, for the
  default codec and the two example codecs by `P1`.
- `AXIOM-bytes`: `Bytes::from(Vec<u8>)` and `BytesMut::from(Bytes)` for a
  uniquely owned buffer keep the allocation. Source: `bytes` 1.12.2
  documentation and ADR 010's 2026-11-20 addendum. Boundary: `INV-storage`.
  Exercised on the locked version by the storage witnesses.
- `AXIOM-encoder-copy`: `tokio-util` 0.7.20's `LengthDelimitedCodec` encodes
  `Bytes` by `extend_from_slice` into the write buffer, so one copy into the
  transport buffer is inherent and is not a regression. Source: `tokio-util`
  `codec/length_delimited.rs` (`Encoder<Bytes>` delegates to the `&[u8]`
  encoder). Boundary: the `framed` counter seam; not asserted against.
- `AXIOM-tcp`: TCP delivers bytes in order without loss on loopback. Boundary:
  the TCP suite, which reads complete frames and never infers boundaries from
  read sizes.
- `AXIOM-tokio-sink`: `FramedWrite` writes frames in the order `send` is
  called. Boundary: `INV-trace-order`.

### Methods per obligation

- Obligation: `INV-sole-seam`.
  Method: call-graph inspection plus a compile-level check. Rationale: it is a
  structural fact about source, not about values; the durable guard is item
  11.2.3. Domain: all non-test code in `src/`. Artefact: the inventory command
  in `EP-M4`, recorded as `EV-seam-inventory`, and the ADR 010 addendum.
  Evidence: exactly one non-test function body in `src/` contains
  `wrap_payload(` outside `impl FrameCodec` blocks. Non-vacuity: before `EP-M2`
  the same command lists five, which is the recorded red state.
- Obligation: `INV-payload` and `L-refine`.
  Method: property test `P1` plus the TCP suite. Rationale: a relation over a
  cheap, broad input space with an independent oracle. Domain: payload lengths
  0 to 4,096, arbitrary bytes, three codecs (`LengthDelimitedFrameCodec`,
  `FixedHeaderFrameCodec`, `MysqlFrameCodec` from `src/codec/examples/`).
  Oracle: wire bytes built by hand in the test from the documented layout (for
  the default codec, a four-byte big-endian length then the payload), never by
  calling the codec under test. Artefact: `src/codec/tests/transport_seam.rs`.
  Evidence: `cargo test --all-features --lib transport_seam` passes with a
  non-zero test count. Non-vacuity: classify generated lengths as empty, one
  byte, below limit, at limit; fail the test if a class is unseen. Seeded
  fault: make the seam drop the last payload byte; the property must fail on a
  byte mismatch.
- Obligation: `INV-storage`.
  Method: named unit tests, one per changed hand-off. Rationale: three specific
  hand-offs, not a range. Artefact: `src/codec/tests/transport_seam.rs` (seam,
  default server codec), `src/client/tests/frame_codec.rs` (client seam path
  with a recording sink). Evidence: the frame payload's `as_ptr()` equals the
  input's for a 48-byte uniquely owned payload. Non-vacuity: seeded fault
  replacing the argument with `Bytes::copy_from_slice(&payload)`; the test must
  fail on pointer inequality. These are the minimum witnesses for this change;
  the full regression matrix is item 11.2.3.
- Obligation: `INV-stage-order`.
  Method: parameterized unit tests through `ActorFrameSink` with a recording
  sink and recording hook, plus one TCP case. Domain: single envelope,
  fragmented envelope (two and three fragments), follow-ups. Artefact:
  `src/app/codec_driver_tests/seam_stage_order.rs`. Evidence: the recorded
  event list equals the expected list exactly (`pretty_assertions`).
  Non-vacuity: seeded fault swapping `before_send_frame` and the seam call does
  not compile or fails the order assertion; record which.
- Obligation: `INV-trace-order`.
  Method: property test `P2` over operation sequences plus TCP cases. Domain:
  sequences of 1 to 16 envelopes with payload lengths 0 to 512 and a fragment
  capacity of 1 to 64. Oracle: the input sequence chunked by an independent
  `slice::chunks` computation. Artefact: extend
  `src/app/codec_driver_tests/fragmentation_properties.rs`. Non-vacuity:
  require at least one generated case with three or more fragments; seeded
  fault reversing the drained output must fail.
- Obligation: `INV-failure`.
  Method: parameterized unit tests with failing serializer and failing sink,
  plus TCP disconnect cases. Artefact: existing
  `src/app/codec_driver_tests/second_fragment_failure.rs` (must stay green
  unchanged), new client cases in `src/client/tests/`, and the TCP suite.
  Evidence: error variants matched with `googletest` matchers; write-attempt
  counts asserted. Non-vacuity: a forced extra write attempt must fail the
  count assertion.
- Obligation: `INV-bridge-free`.
  Method: recorded compile experiment (negative and positive control).
  Rationale: the claim is about compilation, and the durable removal is item
  11.2.2. Artefact: transcript in `Artefacts and notes`, recorded as
  `EV-bridge-independence`. Evidence and non-vacuity: see `EP-M1`; the positive
  control shows the build does fail when a bridge that tests need is removed.
- Obligation: `INV-counters` and `L-client-conversion`.
  Method: existing suites unchanged. Evidence: `tests/client_send_counters.rs`,
  `wireframe_testing/tests/copied_bytes.rs` and `make test-feature-gate` pass
  with no edit to their expectations.

Property-test hygiene: use the repository's deterministic runner helper where
the neighbouring tests do (`src/codec/tests/property/`), record the case count
in the test name or a constant, and commit any `proptest-regressions` file a
failure produces. Every seeded fault is applied in the working tree, observed
to fail for the stated reason, reverted with `git checkout -- <file>`, and its
transcript recorded; no fault is ever committed.

### Formal verification decision

Verus is not warranted for this change. Verus is the right tool when a pure
kernel carries a property over an unbounded domain. This change introduces no
such kernel: `INV-sole-seam` and `L-provenance` are facts about the call graph;
`INV-bridge-free` is a fact about compilation; `INV-payload` rests on a
one-line equational step and on the codec contract, which is third-party to
this change; `INV-stage-order`, `INV-trace-order` and `INV-failure` concern
asynchronous I/O sequencing, which Verus does not model. Extracting an
artificial pure function only to have something to prove would be the
artificial proof obligation this process is meant to avoid. In addition,
`make verus` is a stub until roadmap item 15.5.2 and no `verus/` directory
exists, so a proof here would first require that infrastructure.

Kani is not warranted: there is no bounded pure function, dispatch selector, or
`unsafe` block, and Kani does not model async. `make kani` is also a stub
(roadmap 15.3.1).

Stateright and Loom: the change adds no actor state, transition, or shared
memory. `make test-verification` and `make check-loom-warnings` are run as
regression checks because the seam compiles in those configurations.

What stronger methods would add, and when to stop and revise this plan: if
implementation introduces a pure decision function, for example a provenance
classifier (packet path versus already-native) or an explicit stage sequencer
with three or more states, stop, set the status to `BLOCKED`, and revise the
plan with a proof sketch before designing the executable code. The statements
such a revision would start from are:

- Stage-order safety: for every finite sequence of stage events accepted by
  the sequencer, `Seam` occurs exactly once and precedes `before_send`, which
  precedes `write`. Preconditions: the sequence starts in the initial state.
  The proof would be by induction on the sequence; the transition relation is
  the representation.
- Provenance totality: the classifier maps every outbound item to exactly one
  of the two provenances, and only the packet-path branch reaches `Seam`.

No `assume`, `admit`, trusted or external proof body may be added to make such
scaffolding compile, and a stubbed `make verus` run is never evidence. The
real-socket and behavioural tests remain required even if a proof is later
added: a proof would establish the kernel's property, and the tests establish
that the running system uses the kernel.

### Suggested BDD features

Proposed feature, adopted in `EP-M1`, at
`tests/features/codec_driver_boundary.feature`, bound in
`tests/scenarios/codec_driver_boundary_scenarios.rs` with steps in
`tests/steps/codec_driver_boundary_steps.rs` and a world in
`tests/fixtures/codec_driver_boundary.rs`. Runner: `make test-bdd`. Evidence
identifier: `EV-bdd`.

```gherkin
@codec_driver_boundary
Feature: The codec driver owns transport-frame emission
  Transport frames reach the socket only through the codec driver, in a fixed
  stage order, whatever produced the packet.

  Scenario: A handler reply is framed once and hooked once
    Given a server using the default codec with a recording before-send hook
    When a client sends one request and reads one reply frame
    Then the reply bytes equal the length prefix followed by the serialized envelope
    And the hook observed exactly one codec-wrapped frame

  Scenario: A fragmented reply is written contiguously and in order
    Given a server using the default codec with a fragment capacity of 16 bytes
    When a handler replies with a 40 byte payload
    Then the client reads three fragment frames with indices 0, 1 and 2
    And only the last fragment is marked final

  Scenario: A protocol-native codec keeps its own header
    Given a server using the fixed-header example codec
    When a client sends one request and reads one reply frame
    Then the reply bytes equal the fixed header followed by the serialized envelope

  Scenario: A serialization failure writes nothing
    Given a server whose serializer rejects the reply
    When a client sends one request
    Then no reply frame is written
    And the connection reports a serialization failure

  Scenario: A write failure stops the fragment batch
    Given a server whose transport fails on the second write
    When a handler replies with a payload that needs three fragments
    Then exactly two writes are attempted
    And no later fragment is written

  Scenario: A client request and a streamed request body use the same framing
    Given a client using the default codec against a raw byte peer
    When the client sends one request and one two-chunk streaming body
    Then the peer reads three frames whose bytes equal the expected layout
```

Scenarios map to `INV-payload` and `INV-stage-order` (first and third),
`INV-trace-order` (second), `INV-failure` (fourth and fifth), and the client
half of `INV-payload` (sixth). Follow `docs/rstest-bdd-users-guide.md`: steps
may be `fn` or `async fn`, fallible steps return `TestResult`, and no step
mutates the process environment.

## Plan of work

Work under Option A of `D1`. Each milestone is test-first: add the smallest
failing or characterizing test, observe it, change production code, observe
green, refactor. Commit after each green step; checkpoint commits end with
`[skip ci]`, the commit that completes a milestone does not.

### `EP-M1` Characterize the boundary and prove bridge independence

Assigned: `GAP-bridge-proof`, `GAP-socket-evidence`; `INV-stage-order`,
`INV-trace-order`, `INV-failure`, `INV-bridge-free`. No production code
changes. This milestone is valid under every `D1` option.

1. Add `tests/codec_driver_boundary_tcp.rs` with a module comment. Use
   `spawn_server`, `read_frame`, `stop` and `EVENT_TIMEOUT` from
   `tests/common/server_harness.rs` and a raw `tokio::net::TcpStream` peer so
   that the oracle does not share code with the server. Cases (`rstest`,
   returning `TestResult`): single reply; two requests on one connection, small
   then fragmented; push then reply; streamed reply with terminator and
   `on_command_end` after it; `before_send` mutation visible on the wire; hook
   output exceeding `max_frame_length` closes the connection with no partial
   frame; peer disconnect mid-reply runs teardown once and the server drains;
   the fixed-header example codec. For the client half, bind a
   `tokio::net::TcpListener`, connect a `WireframeClient`, and read raw bytes
   for: one request, one fragmented request, a two-chunk streaming send, and a
   multiplexed `call_payload`. Compare bytes with `pretty_assertions`; match
   errors with `googletest`. These are characterization tests: they must pass
   before any production change. That is their purpose, and the red stage for
   the seam comes in `EP-M2`.
2. Add the behavioural feature above with its scenarios, steps and world, and
   the `pub mod` line in `tests/fixtures/mod.rs`. Follow the
   `zero_copy_baseline` wiring.
3. Add `src/app/codec_driver_tests/seam_stage_order.rs` (stage order through
   `ActorFrameSink` with a recording sink and hook) and extend
   `fragmentation_properties.rs` with `P2`.
4. Run the bridge-independence experiment on a scratch commit, never on the
   branch tip that is pushed:

   ```bash
   git switch --detach
   # Edit: delete `impl CorrelatableFrame for Vec<u8>` from src/correlation.rs.
   cargo check --lib --no-default-features --features serializer-bincode 2>&1 \
     | tee /tmp/bridge-neg-wireframe-11-2-1.out; echo "exit ${PIPESTATUS[0]}"
   cargo check --lib 2>&1 | tee /tmp/bridge-default-wireframe-11-2-1.out
   echo "exit ${PIPESTATUS[0]}"
   # Positive control: the same deletion must break a build that uses it.
   cargo check --lib --tests --features test-support 2>&1 \
     | tee /tmp/bridge-pos-wireframe-11-2-1.out; echo "exit ${PIPESTATUS[0]}"
   git checkout -- . && git switch 11-2-1-zero-copy-actor-and-codec-driver-boundary
   ```

   Expected: the two library checks exit 0 (production does not need the
   bridge); the positive control exits non-zero with `E0277` naming
   `CorrelatableFrame` for `Vec<u8>` (the experiment can fail, so the pass is
   not vacuous). If a library check fails, record the dependent site, set the
   status to `BLOCKED`, and escalate: production depends on a bridge and the
   plan's premise is wrong. Record the three exit codes and the first error
   line of the positive control as `EV-bridge-independence`.

Focused commands and expected results:

```bash
cargo test --all-features --test codec_driver_boundary_tcp 2>&1 \
  | tee /tmp/tcp-wireframe-11-2-1.out; echo "exit ${PIPESTATUS[0]}"
cargo test --all-features --lib seam_stage_order 2>&1 \
  | tee /tmp/stage-wireframe-11-2-1.out; echo "exit ${PIPESTATUS[0]}"
make test-bdd 2>&1 | tee /tmp/bdd-wireframe-11-2-1.out; echo "exit ${PIPESTATUS[0]}"
```

Each exits 0 with a non-zero count of matching tests and no failures. Then run
the milestone gates in `Concrete steps`.

### `EP-M2` Introduce the transport-framing seam on the server

Assigned: `GAP-emitters` (server), `INV-sole-seam`, `INV-payload`,
`INV-storage`; decisions `D2`.

1. Red: add `src/codec/tests/transport_seam.rs` with `P1`, the storage
   witness, and a signature test that calls the seam with a `Bytes` clone of a
   retained handle. Register it in `src/codec/tests/mod.rs`. Run
   `cargo test --all-features --lib transport_seam`; it must fail to compile
   with `E0425` (unresolved name) because the seam does not exist. A compile
   failure is the nearest available red stage for a new symbol; record the
   error line.
2. Green: add `src/codec/transport_frame.rs`, a crate-private module with a
   `//!` comment that states the boundary rule and cites ADR 010, containing:

   ```rust
   /// Turn serialized payload bytes into `codec`'s transport frame.
   pub(crate) fn wrap_transport_payload<F: FrameCodec>(codec: &F, payload: Bytes) -> F::Frame {
       codec.wrap_payload(payload)
   }
   ```

   The documentation comment must say that this is the only production caller of
   `FrameCodec::wrap_payload`, that already-native frames do not pass through
   it, and that conversions from `Vec<u8>` happen before it at sites owned by
   other roadmap items. Give it a `text` fence example, because a private
   item's doctest cannot name private paths. Declare the module in
   `src/codec/mod.rs` with the same `cfg` as the neighbouring runtime modules,
   so that it compiles under `cfg(loom)` wherever its callers do.
3. Replace the call in `encode_message_frame` (`src/app/outbound_encoding.rs`)
   with
   `wrap_transport_payload(codec, crate::benchmark_counters::bytes_from_vec(bytes))`.
   Change nothing else in that function. Update the module comment's wording
   about where wrapping happens.
4. Apply the seeded faults for `INV-payload`, `INV-storage` and
   `INV-stage-order`, record each failure, and revert each.

Focused commands: the `transport_seam` and `seam_stage_order` tests, the TCP
suite, `cargo test --all-features -p wireframe_testing --test copied_bytes`, and
`make test-feature-gate`. All exit 0 with expectations unedited.

### `EP-M3` Route every client emission path through the seam

Assigned: `GAP-emitters` (client), `GAP-client-vec-entry`, `INV-sole-seam`,
`INV-storage`, `INV-counters`, `L-client-conversion`.

1. Red: in `src/client/tests/frame_codec.rs` add a test that drives the new
   client framing entry with a shared `Bytes` and asserts storage identity at a
   recording sink. It fails to compile until step 2.
2. In `src/client/send_pipeline.rs`, change `write_frame` to take
   `payload: Bytes` and call `wrap_transport_payload`. Move the single
   `crate::benchmark_counters::bytes_from_vec(bytes)` call to its caller
   `send_unfragmented`, after the hooks, keeping the explanatory comment. The
   span length argument stays the payload length. `Vec<u8>` now ends at the
   hook boundary, which item 12.2.1 owns.
3. In `src/client/send_streaming/core.rs`, change `emit_stream_frame` to call
   `wrap_transport_payload(&self.codec, Bytes::from(payload))`. Keep
   `Bytes::from` (see `D5`).
4. In `src/client/multiplex/handle.rs`, replace both `self.codec.wrap_payload`
   calls with the seam. This file is at 380 lines; the replacement is
   line-neutral, and the count must be checked before committing.
5. Apply the seeded faults for the client witnesses; record and revert.

Focused commands: `cargo test --all-features --lib client::`, the TCP suite,
`cargo test --all-features --test client_send_counters`, `make test-bdd`. All
exit 0 with expectations unedited.

### `EP-M4` Documentation and delivery closure

Assigned: `GAP-adr-inventory`, `REQ-no-shim`; decisions `D6`, `D7`.

1. Record the seam inventory, `EV-seam-inventory`. Use CodeGraph
   `codegraph_search_by_pattern` with pattern `wrap_payload\(` and scope
   `function_body`, and list the non-test results under `src/` that are not
   `FrameCodec::wrap_payload` implementations. Expected: exactly one,
   `wrap_transport_payload`. Then `codegraph_get_callers` on it. Expected
   production callers: `encode_message_frame`, `write_frame`,
   `emit_stream_frame`, `call_payload`, `call_payload_inner`.
2. Append a dated addendum to ADR 010 titled for the transport-framing seam.
   It supersedes, by name, the "Tracked transport-frame call sites" section and
   the Decision Outcome sentence "Today the only production
   `FrameCodec::wrap_payload` caller is the codec-driver path in
   `src/app/outbound_encoding.rs`". It states the boundary as implemented (the
   seam, its five callers, the already-native path), states that 11.2.2 and
   11.2.3 remain open and what each now targets, and records the bridge
   independence result. It claims no copy removal.
3. Update the "Actor and codec-driver boundary" section of
   `docs/developers-guide.md`: name the seam and its module, state the rule
   (new emission paths call the seam; nothing else calls `wrap_payload`), the
   reuse strategy (server and client share one function; a new transport or
   client mode reuses it rather than wrapping locally), and why Verus was not
   used, so that the verification reasoning is not left only in this plan.
4. Update `docs/frame-vec-u8-inventory.md` (coordination notes) and tick
   `docs/zero-copy-frame-and-payload-migration-roadmap.md` item 2.2.1 with its
   two sub-items, citing the evidence identifiers.
5. `docs/users-guide.md`: no change is expected, because no consumer-visible
   behaviour or public API changes. Confirm with `EV-public-api-diff`; the
   command below must print nothing. If it prints anything, stop: an interface
   tolerance is hit.

   ```bash
   git diff BASE -- src \
     | grep -E '^[+-]\s*pub (fn|struct|enum|trait|type|const|mod|use) '
   ```

6. Search live documentation for stale claims and fix only those this change
   falsifies: `wrap_payload` call-site statements and `write_frame` signatures.
   Exclude `docs/execplans/` (historical) from edits.
7. Add a `CHANGELOG.md` entry under `Unreleased` only if the repository's
   convention records internal refactors; at the base revision the section
   lists consumer-visible changes, so the default is no entry.
8. Only when every evidence identifier is recorded in `Artefacts and notes`,
   tick 11.2.1 in `docs/roadmap.md`, run the full gates, reconcile
   `Conformance basis`, and set the status to `COMPLETE`. Leave 11.2.2 and
   11.2.3 unchecked.

## Milestones and plateaus

- `EP-M1`. Outcome: the boundary's contracts are pinned by real-socket,
  behavioural, and driver tests, and bridge independence is recorded.
  Requirements: `REQ-explicit-stages`, `REQ-bridge-free`, `REQ-actor-packet`.
  Evidence: `EV-tcp-suite`, `EV-bdd`, `EV-bridge-independence`. Conformance: no
  production diff; design untouched; no public or dependency change; trace
  links current. Recovery: tests only; revert the commit to undo. Remaining:
  the seam. Compatibility: none.
- `EP-M2`. Outcome: the server frames through the seam. Requirements:
  `REQ-sole-emitter` (server), `REQ-no-hidden-copy`. Evidence:
  `EV-storage-witness` (server), `EV-tcp-suite` green unchanged. Conformance:
  stage order unchanged; counters unchanged; no public change. Recovery: revert
  the single production commit; `EP-M1` tests stay valid. Remaining: client
  sites. Compatibility: none.
- `EP-M3`. Outcome: one production `wrap_payload` caller; the client framing
  entry takes `Bytes`. Requirements: `REQ-sole-emitter`, `REQ-bridge-free`.
  Evidence: `EV-client-seam-signature`, `EV-storage-witness` (client),
  `EV-tcp-suite` green unchanged. Conformance: hooks, spans, counters and
  errors unchanged; no public change. Recovery: revert the client commit; the
  server seam stands alone. Remaining: documentation. Compatibility: none.
- `EP-M4`. Outcome: documents match the tree and the roadmap item is closed.
  Requirements: `REQ-no-shim`, `GAP-adr-inventory`. Evidence:
  `EV-seam-inventory`, `EV-public-api-diff`, ADR 010 addendum. Conformance:
  every trace link has recorded evidence; upstream artefacts reconciled.
  Recovery: documentation revert. Remaining: none for 11.2.1; 11.2.2 and 11.2.3
  stay open. Compatibility: none.

No milestone introduces a compatibility layer. The old `write_frame(Vec<u8>)`
signature is private and is changed together with its only caller.

## Concrete steps

Work from the repository root on branch
`11-2-1-zero-copy-actor-and-codec-driver-boundary`. Before starting, re-read
`docs/roadmap.md` item 11.2.1 and the open pull requests named in `Risks`; if
the item is checked or superseded, stop and report instead of repeating work.

Use CodeGraph for navigation. Use the logging pattern below so that exit codes
are never hidden by a pipe:

```bash
run_gate() {
  local label=$1; shift
  "$@" 2>&1 | tee "/tmp/${label}-wireframe-11-2-1.out"
  local status=${PIPESTATUS[0]}
  echo "GATE ${label} EXIT ${status}"
  return "${status}"
}
```

At the end of each milestone run the gates sequentially (delegate to the
`scrutineer` agent, which is the only gate runner for a candidate), never in
parallel:

```bash
run_gate fmt make fmt
run_gate check-fmt make check-fmt
run_gate markdownlint make markdownlint
run_gate nixie make nixie
run_gate lint make lint
run_gate test make test
run_gate test-doc make test-doc
run_gate loom-warnings make check-loom-warnings
run_gate feature-gate make test-feature-gate
run_gate verification make test-verification
run_gate whitespace git diff --check BASE
```

Every line must print `EXIT 0`. `make check-fmt` checks Rust formatting and
Markdown tables; `make markdownlint` includes `make spelling`; `make lint`
covers rustdoc, Clippy with warnings denied, Whitaker, Python docstrings, YAML
and Actions; `make test` builds documentation examples and runs every workspace
target with all features. `make fmt` may rewrite Markdown wrapping; review and
commit what it changes. If `make spelling` regenerates `typos.toml` for
unrelated reasons, do not commit that here.

Builds queue behind shared compile admission. A build that prints
`waiting for a compile slot` is not hung; do not kill, retry, or bypass it.

Separate from ordinary gates:

- Proof checks: none. `make kani` and `make verus` are stubs and are not run
  as evidence.
- Host-only, informational: `make bench-codec`. It is not a gate and no
  throughput claim is made; run it only if the owner asks.
- Scheduled lanes not run on pull requests: `make test-loom` and mutation
  testing. Neither is required for this change.
- Human-only: none.

Push after every commit over SSH as `leynos`. Pull-request CI runs only at the
four milestone commits.

## Validation and acceptance

Acceptance is behaviour a reviewer can observe:

- `cargo test --all-features --test codec_driver_boundary_tcp` passes at
  `EP-M1` on unmodified production code and still passes, unedited, after
  `EP-M2` and `EP-M3`. This is the evidence that wire bytes, order, errors and
  cleanup did not change.
- `cargo test --all-features --lib transport_seam` fails to compile before
  `EP-M2` step 2 and passes after.
- `make test-bdd` passes with the six `@codec_driver_boundary` scenarios.
- The inventory in `EP-M4` step 1 lists one production `wrap_payload` caller.
- The bridge-independence transcript shows exit 0, exit 0, and a non-zero exit
  with `E0277` for the positive control.
- `tests/client_send_counters.rs`, `wireframe_testing/tests/copied_bytes.rs`
  and the allocation invariants pass with no change to their expectations.
- The public-surface diff command prints nothing.
- Every gate in `Concrete steps` prints `EXIT 0` on the final commit, and the
  pull request's required checks are green (judge by required checks, not by
  the combined commit status).

## Idempotence and recovery

Every step can be repeated. Tests and documentation edits are additive. The
bridge experiment runs on a detached scratch state and is discarded with
`git checkout -- .`; confirm with `git status --short` that nothing remains.
Seeded faults are reverted the same way before any commit.

If a milestone's gates fail, fix forward with checkpoint commits and re-run the
failed gate, reading its log under `/tmp` first. To abandon a published
milestone, add a revert commit; revert `EP-M3` before `EP-M2`. Never rewrite
pushed history. After any rebase, re-verify this plan's observations and
citations against the new base, re-run the seam inventory, and renumber any
`tested-example` identifier or ADR number that `main` has since taken.

If the disk or `/tmp` fills, stop and tell the owner.

## Artefacts and notes

Evidence identifiers to fill in during implementation, each with the commit,
command, exit code and log path: `EV-tcp-suite`, `EV-bdd`,
`EV-bridge-independence`, `EV-storage-witness`, `EV-client-seam-signature`,
`EV-seam-inventory`, `EV-public-api-diff`.

Planning-time transcript, CodeGraph `codegraph_search_by_pattern` for
`wrap_payload\(` at `3965f0f8`, production results only:

```plaintext
encode_message_frame   src/app/outbound_encoding.rs
write_frame            src/client/send_pipeline.rs
emit_stream_frame      src/client/send_streaming/core.rs
call_payload           src/client/multiplex/handle.rs
call_payload_inner     src/client/multiplex/handle.rs
```

## Interfaces and dependencies

One new crate-private item, in `src/codec/transport_frame.rs`:

```rust
pub(crate) fn wrap_transport_payload<F: FrameCodec>(codec: &F, payload: Bytes) -> F::Frame
```

One changed private signature, in `src/client/send_pipeline.rs`: `write_frame`
takes `payload: Bytes` in place of `bytes: Vec<u8>`.

No public item is added, removed, or changed. No dependency or feature is added.
`googletest` and `pretty_assertions` are existing development dependencies and
are used for the new assertions.

## Owner decisions and actions

Only the owner can decide or do the following. Nothing below needs a command
run by hand.

1. Choose the scope in `D1` (A recommended, B, or C). Expected result: the
   plan's status becomes `APPROVED` with the chosen option recorded, or the
   plan is revised.
2. Confirm that an ADR 010 addendum is the right record (`D7`), or ask for a
   new ADR.
3. Confirm that the 11.2.3 guard stays in 11.2.3 (`D6`).
4. State the intended merge order relative to item 11.1.1 (pull request 1109),
   item 11.1.2 (issue 538) and pull requests 1130 and 1135, or accept "rebase
   whichever lands second".
5. Note the three reported findings in `D5`; each needs an owner in another
   item, not here.

To approve, reply on the draft pull request or in the session with "Approved,
option A" (or the chosen option and any changes). Implementation does not start
on silence.

## Out of scope

Removing any copy; changing `Serializer`, `EncodeWith`, `Envelope`,
`PacketParts`, middleware types, or client hooks; moving or removing
`CorrelatableFrame for Vec<u8>` or `Packet for Vec<u8>`; channels, the
dead-letter queue, and replay buffers; allocation and pointer-reuse regression
suites; the durable `wrap_payload` guard; inbound decode; the direct response
helpers' behaviour; native-protocol dispatch under proposed ADR 0033;
benchmarks and throughput claims; Kani, Verus, Loom and Stateright additions;
and correcting historical ExecPlans.

## Revision note

Initial draft, 2026-12-23. It incorporates the Wyvern reconnaissance and the
expert design review recorded in `D8`. All implementation milestones await the
owner's scope decision and approval.
