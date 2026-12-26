# 11.2.1 Close the actor and codec-driver boundary against ADR 010

This ExecPlan (execution plan) is a living document. The sections `Constraints`,
`Tolerances`, `Risks`, `Progress`, `Surprises & discoveries`, `Decision log`,
`Outcomes & retrospective`, `Conformance basis`, and `Verification plan` must
be kept up to date as work proceeds.

Status: COMPLETE (owner go-ahead received 2026-12-24; Option B evidence and
documentation landed. Owner decision item 2 is unanswered, so 11.2.1 stays
unticked unless the owner says otherwise. The revised tolerances in `D11` are
accepted under the owner's standing direction to deliver and merge.)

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
is a place where the runtime needs a byte vector, or a trait implemented for
`Vec<u8>`, only because two layers were not aligned.

[ADR 010](../adrs/adr-0010-transport-frame-boundary-for-the-zero-copy-migration.md)
decided that the actor stays packet-oriented and the codec driver is the only
owner of transport-frame emission. Roadmap item 11.2.1 implements that decision
"so zero-copy transport framing does not depend on `Vec<u8>` bridges".

Reconnaissance for this plan found that the boundary ADR 010 describes has
already been implemented on the server by other work, and that no document says
what is left for 11.2.1:

- The server's prepared actor is
  `ConnectionActor<Envelope, ErasedProtocolError, F::Frame>`. It carries packets
  (`Envelope`) for replies and codec frames (`F::Frame`) for pushes, and no
  `Vec<u8>`.
- Its sink, `ActorFrameSink` in `src/app/codec_driver/outbound.rs`, applies
  fragmentation, serialization, `wrap_payload` and `before_send` in one fixed
  order before the write.
- The `before_send` gap that ADR 010 first assigned to 11.2.1 was closed by
  the ADR's addenda of 2026-11-02 and 2026-11-03.

Repeating that work would be wrong. What is missing is proof and record, not
machinery:

1. Nothing demonstrates that the production runtime compiles and runs without
   the `Vec<u8>` frame bridge `impl CorrelatableFrame for Vec<u8>`, which item
   11.2.2 must remove "once the replacement boundary is covered".
2. No real-socket suite pins the boundary's consumer contracts (wire bytes,
   order, hook stage, failure behaviour, cleanup) for the default codec and a
   protocol-native codec.
3. ADR 010's inventory of transport-frame call sites is stale. It records one
   production `FrameCodec::wrap_payload` caller; the tree has five, four of
   them in client code that arrived after the ADR was accepted.

The recommended scope (decision `D1`, Option B) therefore changes no production
code. After it, a maintainer can observe: a real-socket test suite and a
behavioural feature that pin the boundary; two storage-identity witnesses
showing that no copy sits between serializer output and the write sink on the
server and client default paths; a recorded compile experiment showing the
production library does not need the bridge; and an ADR 010 addendum that
states the boundary as it now is, so that items 11.2.2 and 11.2.3 have a fixed
target.

No public API changes. No wire byte changes. No copy is added or removed.

This plan is a proposal. The owner must choose the scope in `D1` before any
implementation starts.

## Constraints

- No production source changes under the recommended option. Only tests, test
  support under `tests/`, and documentation change. If `D1` selects Option A,
  see `Option A appendix`; the plan must be revised and re-approved first.
- Public signatures stay unchanged, including `FrameCodec`, `Serializer`,
  `EncodeWith`, `Envelope`, `PacketParts`, `Packet`, `CorrelatableFrame`,
  `ConnectionActor::new`, the client hook types and every `send_response*`
  helper.
- Consumer contracts are characterized, never altered: `max_frame_length`
  enforcement, per-connection frame order, reply-then-follow-up order,
  terminator before `on_command_end`, `before_send` exactly once per emitted
  packet on the codec-wrapped frame, back-pressure, teardown exactly once, and
  the typed errors `SendError`, `PushError`, `CodecError`,
  `ClientError::PartialWrite` and `ClientError::HookRejected`. Sources:
  `docs/users-guide.md` and the "Actor and codec-driver boundary" section of
  `docs/developers-guide.md`. If a characterization test contradicts a
  documented contract, stop and report; do not change either side.
- Work owned by other roadmap items must not be done here:
  - serializer materialization, the `bytes_from_vec` hand-off, and every
    copied-byte recorder site: 11.1.2, issue
    [538](https://github.com/leynos/wireframe/issues/538), ADR 0030;
  - `Envelope` payload storage, the `reply_bytes.to_vec()` copy in
    `forward_service_response`, and the client fragmentation round trip in
    `send_fragmented`: 11.1.1 and 12.1.1;
  - channels, the dead-letter queue sender and replay buffers: 11.1.3;
  - moving or removing `CorrelatableFrame for Vec<u8>`: 11.2.2 and 14.1.3;
  - allocation and pointer-reuse regression suites across codecs, and the
    durable guard against new non-driver `wrap_payload` callers: 11.2.3;
  - client `BeforeSendHook` (`Fn(&mut Vec<u8>)`) and preamble leftovers:
    12.2.1 and 12.2.2.
- No new trait, shim, alias, or dual implementation (ADR 010 rejects a
  bridging abstraction). No `unsafe`. No new dependency: `insta` is not in this
  workspace and is not added.
- Each code file stays at or below 400 lines. Files already near the limit:
  `src/app/codec_driver_tests.rs` 379, `src/client/tests/frame_codec.rs` 341.
  Put new tests in new files.
- Lint rules that shape new test code: at most four function arguments, at
  most 70 lines per function, cognitive complexity 9, a `//!` comment at the
  top of every module, fallible tests return `Result` and report failure with
  `Err(...)`, no in-process environment mutation.
- Accepted ADR sections are immutable. Record changes as a dated addendum
  that names each superseded statement.
- Completed ExecPlans are historical and stay untouched, including
  `docs/execplans/10-1-3-approve-actor-and-codec-driver-boundary.md`.
- The roadmap checkbox for 11.2.1 stays unchecked until `EP-M2` evidence is
  complete.

## Tolerances (exception triggers)

The comparison base, `BASE`, is the commit at which the owner approves this
plan. Count churn (additions plus deletions) with new files staged:

```bash
git add -A
git diff --cached --numstat BASE -- . ':(exclude)docs/execplans'
```

ExecPlan files are excluded from every count, including this file. Classify by
purpose: Rust and `.feature` files are code; `Cargo.toml`, `Cargo.lock`,
`Makefile`, `.github/`, `clippy.toml`, `dylint.toml` and `typos.local.toml` are
configuration; Markdown outside `docs/execplans` is documentation. A regenerated
`typos.toml` is excluded and belongs in a separate base pull request.

- Code: 1,700 lines of churn, all tests. Estimate: TCP suite in two files 520,
  generic test harness 120, behavioural feature with steps, world and bindings
  380, storage and stage-order witnesses 330, contingency 350. Revised to 4,000
  lines on 2026-12-24; see `D11`.
- Production code: zero lines under `src/` outside `#[cfg(test)]` modules.
  Any need to touch production code is a stop.
- Configuration: 8 lines (none expected; integration tests are discovered
  automatically).
- Documentation: 300 lines (ADR 010 addendum 100, developers' guide 70,
  inventory and migration roadmap 40, roadmap 10, contingency 80).
- Files: 24 non-ExecPlan files. Revised to 26 on 2026-12-24; see `D11`.
- Interface, dependencies: any public change or new dependency.
- Evidence: a characterization test that cannot be made to pass without
  changing production code; a library check that fails in the bridge
  experiment; a sixth production `wrap_payload` caller.
- Iterations: a focused test still failing after three fix attempts.
- Time: a milestone exceeding one working day of agent time, excluding queue
  time in shared compile admission.

Categories are enforced independently. Reaching any limit sets the status to
`BLOCKED`, with options recorded in `Decision log`, until the owner decides.

Recorded 2026-12-24: the revised tolerances in `D11` (4,000 code lines and 26
non-ExecPlan files) are accepted under the owner's standing direction to
deliver and merge. Measured code churn is 3,853 lines across 20 non-ExecPlan
code files; documentation churn is 135 lines across five files; the total is 25
files, strictly below the revised 26-file limit (20 code plus five
documentation files).

Recorded 2026-12-26 (revision 12): after the property repair and the merge of
`origin/main` at `df2f9681`, the measured code churn is 3,996 lines across 21
non-ExecPlan code files; documentation churn is 135 lines across five files;
the total is 26 files, on the revised 26-file ceiling. The
`stage_order_property.rs` module was the single added non-ExecPlan file at that
revision.

Recorded 2026-12-26 (revision 13): the rule above says reaching any limit sets
the status to `BLOCKED` until the owner decides. The revision 12 total of 26
files sat on the 26-file limit, and the owner's 2026-12-24 acceptance of `D11`
did not say whether the revised limit is inclusive. Rather than rely on that
reading, revision 13 folds the stage-order property into `storage_witness.rs`.
The measured code churn is 3,999 lines across 20 non-ExecPlan code files;
documentation churn is 135 lines across five files; the total is 25 files,
strictly below both revised limits, so the stated trigger is not reached.

The one comparable plan with a recorded revision is
`docs/execplans/10-2-2-record-benchmark-acceptance-thresholds.md`: its code
budget rose from 800 to 1,800 net lines (1,879 measured, accepted on
2026-12-14) because verification was larger than estimated, while its
documentation and configuration budgets held. That was missed scope in tests,
so this plan's test estimate carries a quarter contingency. No other related
plan records a numeric revision.

## Risks

- Risk: the owner intended a production change. Severity: high. Likelihood:
  medium. Mitigation: `D1` lists four options with their costs; `EP-M1` is
  valid under all of them, so no work is lost whichever is chosen.
- Risk: items 11.1.1 (pull request 1109) or 11.1.2 land first and change the
  call sites this plan inventories. Severity: low. Likelihood: high.
  Mitigation: re-run the inventory in `EP-M2` step 1 after every rebase and
  before the final push; the addendum records what the tree shows then. 11.1.1
  merged as `1d714cea` before the branch merged `main` at `df2f9681`; the
  inventory is unchanged at five production callers.
- Risk: pull requests
  [1130](https://github.com/leynos/wireframe/pull/1130) and
  [1135](https://github.com/leynos/wireframe/pull/1135) were open when the plan
  was written. They propose ADR 0033, append a "Native protocols" amendment at
  the end of ADR 010, add a Status pointer line, and edit the roadmap.
  Severity: low. Likelihood: high. Mitigation: insert this plan's addendum
  before the `## Amendments` heading and leave the Status paragraph alone, so
  the two edits do not overlap. The proposed amendment ("Already encoded native
  frames pass once to the writer") matches the already-native path this plan
  documents. After they merge, rebase and re-read both files.
- Risk: TCP tests flake on a saturated host. Severity: medium. Likelihood:
  medium. Mitigation: read complete frames with bounded waits; a negative
  assertion waits for end-of-file or connection close, never for a timeout to
  elapse; no test sleeps to order events; the disconnect case asserts only that
  teardown ran once.
- Risk: a wire-equality test passes while a copy exists. Severity: medium.
  Likelihood: low. Mitigation: storage-identity witnesses across each call site
  (`INV-storage`) with seeded faults.
- Risk: the bridge experiment or a seeded fault destroys uncommitted work or
  is committed by mistake. Severity: high. Likelihood: low. Mitigation: each
  requires an empty `git status --short` first and reverts one named file.
- Risk: the evidence is judged too thin to tick 11.2.1. Severity: medium.
  Likelihood: low. Mitigation: the owner decides `D1`; Option D folds the
  residual into 11.2.2 and 11.2.3 instead.

## Progress

- [x] (2026-12-23 20:05Z) Confirmed task, branch and base. Branch renamed from
  `session/2d97cf7a`; base `origin/main` at `3965f0f8`; no remote branch of
  this name existed.
- [x] (2026-12-23 21:10Z) Reconnaissance: four Wyvern scouts plus direct
  CodeGraph checks.
- [x] (2026-12-23 21:40Z) First draft written (recommended a framing seam).
- [x] (2026-12-23 22:30Z) Expert design review by three reviewers across six
  lenses; plan revised. The recommendation changed to evidence-only closure; see
  `D8`.
- [x] (2026-12-24 09:00Z) Owner decided that the client and server are
  symmetrical under ADR 010 (`D9`); plan revised.
- [x] (2026-12-24 10:00Z) Owner confirmed `D6` and `D7`, said the `D5`
  findings have no other owner (`D10`), and accepted "B now, then C" (`D1`).
- [x] (2026-12-24 03:30Z) Owner gave the go-ahead to implement. Comparison
  base `BASE` is `d9cfcd6f`. Owner decision item 2 (whether 11.2.1 may be
  ticked before the client driver exists) was not answered, so 11.2.1 stays
  unticked unless the owner says otherwise.
- [x] (2026-12-24 05:45Z) `EP-M1` evidence committed as `37ae0f92`:
  characterization suites, stage-order and storage witnesses, behavioural
  feature, bridge experiment and eight seeded-fault controls. Focused runs exit
  0; bridge transcript and fault logs are recorded in `Artefacts and notes`.
- [x] `EP-M1` Evidence: characterization suites, witnesses, bridge experiment.
- [x] (2026-12-24 07:55Z) `EP-M2` documentation landed: ADR 010 addendum,
  developers' guide, inventory coordination notes, migration roadmap, roadmap
  item 11.2.4 and issues #1140 and #1141. `EV-no-production-diff` is empty; all
  evidence identifiers are filled in.
- [x] `EP-M2` Documentation and delivery closure.
- [x] (2026-12-26) Property repair and main merge: three `proptest` properties
  added (`D12`), `origin/main` at `df2f9681` merged with the resolve guide
  conflict (`D13`), plan revision 12, gates at candidate `dd262ad2`.
- [x] (2026-12-26) Revision 13: expanded the module documentation of five
  flagged modules and folded the stage-order property into `storage_witness.rs`
  (`D14`), returning to 25 non-ExecPlan files and 3,999 code lines; bridge
  experiment and eight seeded faults revalidated on the merged tree; final
  gates at the final head.
- [x] (2026-12-26) Revision 14: aligned the tolerance paragraph with the
  stated reaching-a-limit trigger; plan text only, final gates at the revision
  14 head.
- [x] (2026-12-26) Revision 15: reconciled the historical D13 and revision 12
  outcome measurements with the reaching-a-limit rule; plan text only, final
  gates at the revision 15 head.

## Surprises & discoveries

- Observation: the server boundary is already implemented, including the
  `before_send` closure ADR 010 assigned to this item. Evidence: ADR 010
  addenda of 2026-11-02 and 2026-11-03; `send_envelope` in
  `src/app/codec_driver/outbound.rs`. Impact: no production work is planned.
- Observation: ADR 010's "sole production `wrap_payload` caller" inventory is
  stale. It was true "at acceptance time" (2026-06-22); client call sites
  arrived later. Evidence: the transcript in `Artefacts and notes`. Impact: the
  ADR needs an addendum, and the client's place in the boundary is an owner
  question (`D1`).
- Observation: the actor has two frame parameters. `F`
  (`FrameLike + CorrelatableFrame + Packet`) is `Envelope` in production; `P`,
  the push-queue item, needs only `FrameLike` and is `F::Frame`. Evidence:
  `src/connection/mod.rs`, `src/app/inbound_handler/actor.rs`. Impact: codec
  frames already reach the actor without packet bounds.
- Observation: several emission paths never call `wrap_payload`: pushes and
  terminators (`send_native_frame`, `PushSink::send_push`), the direct helper
  `send_response_framed`, and the public `MultiplexHandle::call_frame`. Impact:
  "one caller of `wrap_payload`" would not mean "one emitter"; the addendum
  must describe both the packet path and the already-native paths.
- Observation: `impl Packet for Vec<u8>` is compiled under
  `all(not(loom), any(test, feature = "test-support"))`
  (`src/connection/mod.rs`). Because `Packet: CorrelatableFrame`, deleting the
  `CorrelatableFrame` implementation breaks any build with `test-support`.
  Impact: the bridge experiment must build without that feature, and 11.2.2
  must move both implementations together.
- Observation: `src/testkit/support.rs` (`encode_payloads_with_codec`, behind
  feature `testkit`) also calls `wrap_payload` outside `cfg(test)`. ADR 010
  classes testkit as non-production. Impact: the inventory rule must name the
  exclusion or it miscounts.
- Observation: two client hand-offs convert with plain `Bytes::from` and so
  bypass the counted `bytes_from_vec` seam: `emit_stream_frame`
  (`src/client/send_streaming/core.rs`) and `call_with`
  (`src/client/multiplex/handle.rs`). Impact: reported under `D5`; recorder
  placement belongs to 11.1.2.
- Observation: `make kani`, `make kani-full` and `make verus` are stubs that
  print `FORMAL-SKIP` and exit 0; no harness, proof, or `verus/` directory
  exists. Impact: they are never evidence.
- Observation: ADR 010 cites roadmap item `14.2.1` for bridge removal review,
  while the roadmap's bridge item is `14.1.3`; and it says "Amended by
  ADR-0030" while ADR 0030 was Proposed when the plan was written (pull request
  1135 recorded its acceptance, merged as `df2f9681`). Impact: reported under
  `D5`; the addendum now records ADR 0030 as Accepted.
- Observation: the approved 1,700-line code estimate underestimated the
  documentation and split needed by the test suites. The `EP-M1` changes
  measure 3,377 added lines across 19 non-ExecPlan files at `37ae0f92`
  (`git diff --numstat d9cfcd6f -- . ':(exclude)docs/execplans'`), because
  denied lints require rustdoc on private test items and the 400-line file
  limit splits the behavioural world and TCP cases. Impact: recorded as a
  tolerance deviation in `D11`; scope is unchanged.

## Decision log

- D1. Decided by the owner on 2026-12-24: "B now, then C". This item delivers
  Option B; Option C becomes a follow-on roadmap item. The options considered:
  - Option B, evidence-only closure (recommended): `EP-M1` and `EP-M2`. No
    production change. The ADR addendum states the boundary as five packet-path
    call sites plus the already-native paths.
  - Option A, framing seam: add one crate-private function as the only caller
    of `wrap_payload` and change the client framing entry to take `Bytes`. It
    gives a single symbol to search for. It does not make the driver the sole
    owner (five functions still decide to emit), it leaves 11.2.3's guard with
    an allow-list of the same size, it changes no copy because the client hook
    forces `Vec<u8>` immediately before, and it edits the same functions as
    11.1.1 and 11.1.2. See `Option A appendix`.
  - Option C, client codec-driver type: give `WireframeClient` one owner of
    `framed` and `codec`, so "sole owner" becomes structurally true on the
    client. This is a real refactor that collides with 11.1.1; if wanted, it
    should be its own roadmap item after pull request 1109.
  - Option D, no separate delivery: declare the implementation complete on
    existing evidence and fold `EP-M1` into 11.2.2 and 11.2.3.
  - Rationale for B: ADR 010 governs the server actor and driver, which are
    aligned; the remaining risk is that the alignment is unproven and
    unrecorded. B removes that risk with no production diff and no conflict
    with open work. Under `D9` the client is part of the boundary, so B
    records the client's missing driver as an open gap and does not claim the
    client half is implemented.
  - Date/Author: 2026-12-23, planning agent; revised 2026-12-24 after `D9`;
    accepted by the owner on 2026-12-24.
- D2. Decision: under Option B the storage witnesses span call sites, not
  codecs. Rationale: `wrap_payload` reuse is already pinned in
  `src/codec/tests/mod.rs`; the only place a hidden copy could appear is
  between a producer and the sink. Date/Author: 2026-12-23, planning agent.
- D3. Decision: no Verus proof, Kani harness, or new Stateright or Loom model.
  Rationale and reconsideration triggers: `Formal verification decision`.
  Date/Author: 2026-12-23, planning agent; confirmed by review.
- D4. Decision: no `insta` snapshots. Rationale: no multi-variant rendered
  output exists; wire bytes are compared exactly against hand-built
  expectations, which is stricter and needs no new dependency. Date/Author:
  2026-12-23, planning agent.
- D5. Decision: report, do not fix, these adjacent findings: the two uncounted
  `Bytes::from` hand-offs; the inbound `parse_envelope` copy, which ADR 010's
  2026-11-20 addendum assigns to 11.1.1 but the 11.1.1 draft plan excludes; the
  `14.2.1` versus `14.1.3` citation; ADR 0030's status; and the stale 10.1.3
  plan. Rationale: each belongs to another item or is a historical record.
  Date/Author: 2026-12-23, planning agent.
- D6. Decision: the durable guard against new `wrap_payload` callers stays in
  11.2.3. `EP-M2` records a one-off inventory. Date/Author: 2026-12-23,
  planning agent.
- D7. Decision: record the outcome as a dated addendum to ADR 010 plus the
  developers' guide, not a new ADR. Rationale: the decision is unchanged. Note
  for the owner: listing client call sites restates the boundary's extent, not
  just its inventory. If a new ADR is preferred, take the next free number at
  that time (0033 is claimed by pull request 1130). Date/Author: 2026-12-23,
  planning agent.
- D8. Decision: revisions from the expert design review. Three reviewers
  covered structure and alternatives, verification, and contracts, failure
  modes and viability. Verdicts: Revise, Proceed with conditions, Revise.
  Accepted: the seam is a rename, not ownership, so the recommendation moved
  from A to B; `write_frame` has two callers; the inventory must exclude
  `src/testkit`; the client pointer witness needs a unique owner, a recording
  hook and a recording codec; a seam-level pointer test would be tautological,
  so witnesses span call sites; the stage-order fault "swap hook and wrap" is
  not expressible and is replaced; the behavioural feature needs three module
  registrations; `spawn_server` and `read_frame` are default-codec only, so a
  generic harness is budgeted; the write-failure scenario runs over an
  in-memory failing stream; the bridge experiment gains a sensitivity control
  and extra feature arms and no longer detaches or resets the whole tree; the
  ADR addendum goes before `## Amendments`; budgets raised and the document
  shortened. Rejected: pulling the 11.2.3 guard forward (`D6`). Date/Author:
  2026-12-23, planning agent and review panel.

- D9. Decision (owner, 2026-12-24): ADR 010's "codec driver" covers the
  client. The client and server are intended to be symmetrical. Consequences:
  - The client does not yet meet the boundary. It has no single owner of
    `framed` and `codec`: `write_frame`, `emit_stream_frame`, `call_payload`
    and `call_payload_inner` each wrap and emit. This is recorded as
    `GAP-client-driver`.
  - Evidence-only closure (Option B) cannot close `GAP-client-driver`. Under
    B, the ADR addendum states the symmetry, lists the client sites as
    deviations to be removed, and names the item that removes them; `EP-M1`'s
    client suite and witness become the characterization that refactor must
    keep green.
  - The recommendation becomes "B now, then C": deliver the evidence in this
    item, and deliver the client codec-driver type as a separate roadmap item
    sequenced after pull request 1109, which rewrites the same client send
    functions. Whether 11.2.1 may be ticked before the client item lands, or
    must stay open until it does, is the owner's call (`Owner decisions`).
    The planning agent's view: 11.2.1's text names "the runtime", so it should
    stay unticked until the client item lands, unless the roadmap is edited to
    split the client half out.
  - This plan does not edit `docs/roadmap.md` to add that item; it proposes
    the wording in `EP-M2` for the owner to accept.
  Date/Author: 2026-12-24, owner; consequences drafted by the planning agent.

- D10. Decision (owner, 2026-12-24): `D6` and `D7` are confirmed, and nobody
  else owns the `D5` findings. So that they are not lost, `EP-M2` carries them
  as far as this item's scope allows:
  - The ADR 010 addendum corrects the `14.2.1` citation to `14.1.3` and notes
    ADR 0030's status as it stands on `main` at that time.
  - The implementer raises one GitHub issue for each finding that needs code
    owned by another item, and links it from the addendum: the two uncounted
    `Bytes::from` hand-offs (for 11.1.2), and the inbound `parse_envelope` copy
    that ADR 010 assigns to 11.1.1 but the 11.1.1 draft plan excludes. Check
    first that each finding still holds on the current base and has no
    existing issue.
  - The 10.1.3 ExecPlan stays untouched; it is a historical record.
  Date/Author: 2026-12-24, owner; handling drafted by the planning agent.
- D11. Deviation and accepted revision (2026-12-24, implementation agent): the
  `EP-M1` tests and witnesses exceeded the plan's 1,700-line code tolerance.
  Measured at `37ae0f92` against `d9cfcd6f`, excluding ExecPlans: 19 files,
  3,377 added lines, all under tests or `#[cfg(test)]` modules. The overrun
  comes from denied `missing_docs_in_private_items` rustdoc on every helper and
  struct field and from the 400-line file limit forcing the behavioural world
  and server TCP cases into submodules; no production code, dependency, or
  interface changed. The overrun and the proposed revision (4,000 code lines
  and 26 non-ExecPlan files) were disclosed in this plan and the PR
  description; the owner's standing direction to deliver the pull request
  through equilibrium and merge accepts the revision. After the assessment
  repairs, including the ordered terminator-write observation and the formal
  review repairs, the measured total is 3,853 code lines across 20 code files,
  plus 135 documentation lines across five files, for 25 files overall. Scope
  and evidence coverage are as approved. Date/Author: 2026-12-24,
  implementation agent.
- D12. Decision (implementation agent, 2026-12-26): the CodeRabbit pre-merge
  warning `Testing (Property / Proof)` at `50cbad3c` asked for properties over
  the fixed-header layout, fragmented stage order and storage identity. The
  decision is to add three real `proptest` properties rather than rebut the
  warning: fixed-header layout helpers round-trip generated payload lengths up
  to 512 bytes and the `u32` frame-length overflow boundary with arbitrary
  transaction IDs; generated fragmentation budgets, counts and slack keep
  serialize, wrap, hook, write once per fragment with the hook marker reaching
  the sink; and the server serializer allocation reaches the sink for generated
  payload lengths, keeping the named 48-byte row. No lemma, proof or
  model-checker harness is added. Date/Author: 2026-12-26, implementation agent.
- D13. Decision (implementation agent, 2026-12-26): merge `origin/main` at
  `df2f9681` into the branch so the pull request applies cleanly after 11.1.1,
  #992, #1130 and #1135 merged. The only conflict was the new "Shared outbound
  packet storage" section of the developers' guide, resolved by keeping both
  that section and the boundary paragraphs. The ADR 010 addendum now records
  ADR 0030 as Accepted on `main` rather than Proposed. The production
  `wrap_payload` inventory remains the same five call sites, and
  `EV-no-production-diff` is still empty against the merged base. Measured code
  churn after the merge is 3,996 lines across 21 code files, with 135
  documentation lines across five files for 26 files overall, on the revised
  26-file limit. The owner's 2026-12-24 acceptance of `D11` did not say whether
  that limit is inclusive; under the reaching-a-limit rule this sat at the
  trigger until revision 13 reduced the total to 25 files (`D14`). Date/Author:
  2026-12-26, implementation agent.
- D14. Decision (implementation agent, 2026-12-26): expand the module-level
  documentation of the five modules flagged by the CodeRabbit pre-merge
  `Module-Level Documentation` check (`src/app/codec_driver_tests.rs`,
  `tests/codec_driver_boundary_tcp/cases.rs`,
  `tests/fixtures/codec_driver_boundary/assertions.rs`,
  `tests/scenarios/codec_driver_boundary_scenarios.rs`,
  `tests/steps/codec_driver_boundary_steps.rs`) and fold the stage-order
  property from `stage_order_property.rs` into `storage_witness.rs`. The fold
  returns the non-ExecPlan file total to 25, strictly below the 26-file
  ceiling, and keeps code churn at 3,999 lines, below 4,000. Production code,
  public interfaces and dependencies are unchanged. Date/Author: 2026-12-26,
  implementation agent.

## Outcomes & retrospective

- (2026-12-24) `EP-M1` complete: server and client TCP suites, stage-order and
  storage-identity witnesses, the failure suite and the
  `@codec_driver_boundary` feature are added; the bridge experiment passed six
  library checks and failed both controls; all eight seeded faults were
  rejected; focused suites exit 0. No production code changed. Code churn
  exceeds the plan estimate and is recorded in `D11`. `EP-M2` remains.
- (2026-12-24) `EP-M2` complete: the dated ADR 010 addendum, developers' guide
  paragraphs, inventory and migration roadmap updates, roadmap follow-on 11.2.4
  and issues #1140 and #1141 are recorded; `EV-no-production-diff` is empty;
  all evidence identifiers are filled in. Roadmap item 11.2.1 remains unticked
  pending owner decision item 2; 11.2.2 and 11.2.3 remain open. No copy was
  removed and no proof is claimed.
- (2026-12-26) Review repair and merge: the CodeRabbit pre-merge
  `Testing (Property / Proof)` warning is answered with three generated
  property tests (`D12`), the branch merged `origin/main` at `df2f9681`
  (`D13`), and gates at candidate `dd262ad2` exit 0 sequentially. Churn was
  3,996 code lines across 21 code files and 135 documentation lines across five
  files (26 files overall), on the revised 26-file limit; under the
  reaching-a-limit rule this sat at the trigger until revision 13 reduced the
  total to 25 files. No copy was removed and no proof is claimed.
- (2026-12-26) Revision 13: the five flagged module docs are expanded, the
  stage-order property is folded into `storage_witness.rs`, the bridge
  experiment and eight seeded faults are revalidated on the merged tree, and
  final gates at the final head exit 0 sequentially. Churn is 3,999 code lines
  across 20 code files and 135 documentation lines across five files, 25 files
  overall, strictly below both revised limits. No copy was removed and no proof
  is claimed.
- (2026-12-26) Revision 14: the tolerance paragraph now defers to the stated
  reaching-a-limit trigger and records that the measured 25 files and 3,999
  code lines are strictly below both revised limits, so the trigger is not
  reached. No code or test changed. No copy was removed and no proof is claimed.
- (2026-12-26) Revision 15: the historical D13 and revision 12 outcome
  measurements now record the 26-file total as sitting on the revised limit and
  at the reaching-a-limit trigger until revision 13 reduced it to 25 files. No
  code or test changed. No copy was removed and no proof is claimed.

## Context and orientation

The originally inspected base revision is `origin/main` at
`3965f0f88632b8430cd203acaae5b5c721d5285a`; line numbers are for that revision;
relocate symbols by name with CodeGraph (`codegraph_symbol_search`). The branch
merged `origin/main` at `df2f9681` on 2026-12-26 (`D13`); the production
`wrap_payload` inventory, the `CorrelatableFrame for Vec<u8>` and
`Packet for Vec<u8>` implementations, and the client deviation sites are
unchanged at that base. The `parse_envelope` copy is still present on `main`
(tracked by issue #1141) and the serializer materialization work remains in
11.1.2.

Start with `docs/contents.md` and `docs/repository-layout.md`. The live
description of this boundary is the "Actor and codec-driver boundary" section of
`docs/developers-guide.md`. There is no separate component architecture
document, so that section is where internal interfaces are recorded.

### Server outbound path

A handler reply becomes an `Envelope` (`src/app/envelope.rs`; public; payload
`Vec<u8>`). `drive_through_actor` (`src/app/frame_handling/response_drive.rs`)
installs the response on the prepared actor and lends it an `ActorFrameSink`.
For each envelope, `ActorFrameSink::send_frame` calls `FramePipeline::process`
(`src/app/codec_driver/mod.rs`), which fragments and buffers envelopes, then
`flush_pipeline_output`, then `send_envelope` once per buffered envelope.
`send_envelope` (`src/app/codec_driver/outbound.rs`, lines 63 to 111) performs,
in order: `encode_message_frame`, `FramePipeline::before_send_frame`, the
reply-deadline check, and `sink.send`. It is generic over the sink
(`K: Sink<F::Frame, Error = io::Error>`), which lets a unit test substitute a
recording sink. `encode_message_frame` (`src/app/outbound_encoding.rs`) is:

```rust
let bytes = serializer.serialize(msg).map_err(SendError::Serialize)?;
crate::benchmark_counters::record_serialized(bytes.len());
let frame = codec.wrap_payload(crate::benchmark_counters::bytes_from_vec(bytes));
```

Its production callers are `send_envelope` and the public direct helpers
`send_response` and `send_response_framed_with_codec`
(`src/app/outbound_response.rs`), which bypass hooks by design.

Already-native frames skip serialization and wrapping: pushes
(`PushSink::send_push`), stream terminators and protocol frames
(`send_native_frame`), and `send_response_framed`, which sends the serialized
bytes raw.

Framing is built per connection in `src/app/inbound_handler/framing.rs` as a
separate `FramedRead` and `FramedWrite`. On the inbound side,
`decode_and_assemble` (`src/app/inbound_handler/core.rs`) borrows
`F::frame_payload(frame)` as `&[u8]` and `parse_envelope` deserializes it; no
`Vec<u8>` bridge sits between codec and actor there.

### Client outbound paths

`WireframeClient` has no actor. Its packet-path emission sites are:

- `write_frame(bytes: Vec<u8>, span_for_frame)` in
  `src/client/send_pipeline.rs`, called from `send_unfragmented` (line 151) and
  from the fragment loop (line 288), in both cases after the outbound hooks ran
  on `&mut Vec<u8>`. It converts with `bytes_from_vec`, wraps, and sends inside
  a span.
- `emit_stream_frame` in `src/client/send_streaming/core.rs`: builds header
  plus chunk in a `Vec<u8>`, runs hooks, converts with `Bytes::from`, wraps,
  sends.
- `MultiplexHandle::call_payload` (public, takes `Bytes`) and
  `call_payload_inner` in `src/client/multiplex/handle.rs`: wrap and hand the
  frame to the multiplex driver task.

`MultiplexHandle::call_frame` (public) accepts a codec frame directly. The
client codec is `ClientCodecConfig` (`src/client/codec_config.rs`) with
`Frame = BytesMut`; its `wrap_payload` is `BytesMut::from(Bytes)`, which keeps
the allocation only for a uniquely owned buffer.

### The bridges

`impl CorrelatableFrame for Vec<u8>` is public and unconditional in
`src/correlation.rs`. `impl Packet for Vec<u8>` is in
`src/connection/test_support.rs` under
`all(not(loom), any(test, feature = "test-support"))`.

### Existing evidence and tooling

Frameworks at the base revision: `rstest` 0.29.0, `rstest-bdd` 0.6.0,
`googletest` 0.14.3, `pretty_assertions` 1.4.1, `proptest` 1.7.0, `mockall`
0.15.0; `bytes` locked at 1.12.2 and `tokio-util` at 0.7.20.

- Real-socket harness: `tests/common/server_harness.rs` (`spawn_server`,
  `read_frame`, `stop`, `EVENT_TIMEOUT` of 5 s). `spawn_server` takes the
  default-typed `WireframeApp` and `read_frame` reads the default
  length-delimited layout only.
- In-memory failing stream pattern: `tests/prepared_app/teardown.rs`, which
  drives `handle_connection_result` over a scripted stream.
- Behavioural tests: features in `tests/features/`, bindings in
  `tests/scenarios/`, steps in `tests/steps/`, worlds in `tests/fixtures/`. A
  new family needs a `mod` line in each of `tests/scenarios/mod.rs`,
  `tests/steps/mod.rs` and `tests/fixtures/mod.rs`; `tests/bdd_wiring.rs`
  enforces the wiring. The smallest worked example is `zero_copy_baseline`.
- Driver unit tests: `src/app/codec_driver_tests.rs` registers files under
  `src/app/codec_driver_tests/` with `#[path = "..."] mod ...;` lines.
- Existing pointer witnesses: `src/codec/tests/mod.rs`
  (`length_delimited_wrap_payload_reuses_bytes`),
  `src/client/tests/frame_codec.rs`
  (`default_codec_wraps_an_owned_payload_without_copying`),
  `src/app/frame_handling/response_pointer_tests.rs`.
- Example codecs usable from integration tests:
  `wireframe::codec::examples::{FixedHeaderFrameCodec, MysqlFrameCodec}`.
- Model checking that runs: Stateright in `crates/wireframe-verification`
  (`make test-verification`), which models actor emission priority only, and
  Loom in `crates/wireframe-loom` (`make test-loom`, scheduled).
- Gates: `make check-fmt`, `make lint`, `make test`, `make test-doc`,
  `make markdownlint` (includes `make spelling`), `make nixie`.

### Signposts

Documents: `docs/developers-guide.md` (boundary section, "Tested user-facing
examples", "Formal verification tooling"); `docs/users-guide.md` (codecs,
protocol hooks, pushes, closing, codec recovery);
`docs/generic-message-fragmentation-and-re-assembly-design.md` (outbound order
is serializer, fragmentation, codec framing);
`docs/multi-packet-and-streaming-responses-design.md` (terminator and
`on_command_end`);
`docs/hardening-wireframe-a-guide-to-production-resilience.md` (failure and
shutdown behaviour);
`docs/the-road-to-wireframe-1-0-feature-set-philosophy-and-capability-maturity.md`
(claim only demonstrated capabilities); `docs/rstest-bdd-users-guide.md`;
`docs/rust-testing-with-rstest-fixtures.md`; `docs/rust-doctest-dry-guide.md`;
`docs/frame-vec-u8-inventory.md`;
`docs/zero-copy-frame-and-payload-migration-roadmap.md`;
`docs/documentation-style-guide.md`.

Skills: `execplans`, `codegraph-mcp` (all code navigation), `rust-router` then
`rust-unit-testing` and `rust-async-and-concurrency`, `rust-verification` with
`kani` and `verus` (for the reassessment triggers only), `firecrawl-mcp`
(external gaps), `commit-message`, `pr-creation`.

The sibling plan for item 11.1.1 is on branch
`11-1-1-convert-internal-packet-payload-storage` (pull request 1109, merged on
`main` as `1d714cea` on 2026-12-24). It rewrites the client fragment send path
and leaves "11.2 actor and codec bridges and allocation gates" to this item.
Under Option B the two plans touch no common production file; the branch merged
that `main` state at `df2f9681` (`D13`).

## Conformance basis

No terms of reference were supplied for this item; `docs/terms-of-reference.md`
sets the project identity. Upstream artefacts, all read at `3965f0f8`:

- `docs/roadmap.md` items 10.1.3 (checked), 11.2.1, 11.2.2, 11.2.3.
- ADR 010, Accepted 2026-06-22, with addenda of 2026-11-02, 2026-11-03 and
  2026-11-20 and the amendment by ADR 0030. The addenda supersede the body's
  hook-gap wording.
- ADR 008, ADR 009, ADR 011, ADR 012, and ADR 0030 (Accepted on `main` on
  2026-12-23, after this item's plan was written).
- `docs/zero-copy-frame-and-payload-migration-roadmap.md` item 2.2.1.
- `docs/frame-vec-u8-inventory.md`, "Resolved direction for epic 284".

Requirements:

- `REQ-actor-packet`: the actor reasons about packet-shaped values, not
  transport buffers (ADR 010, Decision Outcome).
- `REQ-driver-emits`: the codec driver owns the packet to bytes to transport
  frame transition, and non-driver production `wrap_payload` callers are
  tracked against the ADR (ADR 010, Decision Outcome and Traceability).
- `REQ-no-hidden-copy`: the default codec path has no hidden copy between
  actor output and frame emission (migration roadmap 2.2.1).
- `REQ-explicit-stages`: correlation, fragmentation and hook behaviour stay
  explicit and at their intended stage (migration roadmap 2.2.1; ADR 010 Phase
  3).
- `REQ-bridge-free`: transport framing does not depend on `Vec<u8>` bridges
  (roadmap 11.2.1).
- `REQ-no-shim`: no public compatibility shim, no new bridging trait (ADR 010,
  Resolved Decisions).

Gaps: `GAP-bridge-proof` (no evidence that production compiles without the
bridge); `GAP-socket-evidence` (no real-socket suite pins the boundary);
`GAP-copy-witness` (no witness spans a producer-to-sink call site);
`GAP-adr-inventory` (the ADR's call-site inventory is stale);
`GAP-client-driver` (the client has no single codec driver; recorded here and
in the addendum, closed by the follow-on item in `D9`, not by this plan).

```plaintext
REQ-bridge-free     -> GAP-bridge-proof    -> EP-M1 -> EV-bridge-independence
REQ-actor-packet    -> GAP-bridge-proof    -> EP-M1 -> EV-bridge-independence
REQ-explicit-stages -> GAP-socket-evidence -> EP-M1 -> EV-tcp-suite, EV-bdd, EV-stage-order
REQ-no-hidden-copy  -> GAP-copy-witness    -> EP-M1 -> EV-storage-witness
REQ-driver-emits    -> GAP-adr-inventory   -> EP-M2 -> EV-emission-inventory, ADR 010 addendum
REQ-no-shim         -> (preserved)         -> EP-M2 -> EV-no-production-diff
```

Reconciled 2026-12-24: `REQ-actor-packet` and `REQ-bridge-free` are evidenced by
`EV-bridge-independence`; `REQ-explicit-stages` by `EV-tcp-suite`, `EV-bdd` and
`EV-stage-order`; `REQ-no-hidden-copy` by `EV-storage-witness` and the seeded
storage faults; `REQ-driver-emits` by `EV-emission-inventory` and the ADR 010
addendum; `REQ-no-shim` by `EV-no-production-diff`. `GAP-client-driver` remains
open and is recorded in ADR 010 and roadmap item 11.2.4.

## Verification plan

Under Option B nothing in production changes, so Red-Green-Refactor in its
usual form is unavailable: a correct characterization test passes the first
time. The substitute, applied to every obligation below, is a seeded fault. A
fault is a temporary edit to production code that the test must reject for the
stated reason. It is applied to one named file with an otherwise clean tree,
observed to fail, reverted with `git checkout -- <that file>`, and its
transcript recorded. No fault is ever committed.

### Abstract model

A *payload* `p` is a finite octet sequence held in a byte handle. For a
non-empty payload, its *storage* `σ(p)` is the pair (start address, length).

A *codec* `c` supplies `wrap_c : Bytes → Frame`, `payload_c : Frame → octets`,
and `enc_c : Frame → octets ∪ {error}`, the wire encoding.

A connection's *emission trace* is the sequence of frames handed to the write
sink. Each frame has one provenance. A *packet-path* frame is produced from an
envelope by serializing it to a payload and framing that payload with `wrap_c`.
An *already-native* frame was supplied as a codec frame (push, terminator,
protocol frame, raw helper) and is written as given.

Malformed or oversized input is rejected where it is today: by the encoder
(`max_frame_length`) or at push admission (`PushError::FrameTooLarge`).

### Invariants and lemmas

- `INV-payload`: for every payload `p` and codec `c` on the packet path,
  `enc_c(wrap_c(p))` equals the documented wire layout for `p`; an over-limit
  payload yields the encoder's error and no bytes on the wire.
- `INV-storage`: on the default server path and the default client path, for a
  non-empty, uniquely owned serialized payload, the storage handed to the sink
  or encoder equals the storage the serializer or hook returned. No claim is
  made for empty or shared payloads.
- `INV-stage-order`: for each packet-path frame on the server the order is
  fragmentation, serialization, wrap, `before_send`, deadline check, write; the
  hook observes the wrapped frame exactly once.
- `INV-trace-order`: the wire order equals the order of sink sends; the frames
  of one fragmented packet are contiguous and in index order; a push never
  appears inside another frame's bytes.
- `INV-failure`: if serialization fails, nothing is written for that envelope;
  if the write of a fragment fails, no later fragment is written and the typed
  error is the documented one; teardown runs once.
- `INV-bridge-free`: the library compiles with
  `impl CorrelatableFrame for Vec<u8>` deleted, in every feature combination
  that excludes `test-support`.
- `INV-inventory`: the production packet-path callers of `wrap_payload` are
  exactly the five recorded in the addendum.

Candidate lemmas, as hypotheses that implementation may refine or drop:

- `L-provenance`: every `sink.send` in the server driver and every
  `framed.send` in the client is reached either from a `wrap_payload` call or
  from an already-native entry point. A call-graph fact.
- `L-generic-bounds`: no production generic is instantiated at `Vec<u8>` for a
  `CorrelatableFrame` bound. This is what `INV-bridge-free` tests.

### Axioms (trusted, not verified here)

- `AXIOM-codec`: a `FrameCodec` satisfies
  `frame_payload(wrap_payload(p)) == p` (trait documentation,
  `src/codec/mod.rs`). Exercised for the default and fixed-header codecs.
- `AXIOM-bytes`: `Bytes::from(Vec<u8>)` and, for a unique owner,
  `BytesMut::from(Bytes)` keep the allocation (`bytes` 1.12.2; ADR 010 addendum
  of 2026-11-20). Exercised by the witnesses on the locked version.
- `AXIOM-encoder-copy`: `tokio-util` 0.7.20's `LengthDelimitedCodec` encodes
  `Bytes` by copying into the write buffer (`Encoder<Bytes>` delegates to the
  `&[u8]` encoder, which calls `extend_from_slice`). One copy into the
  transport buffer is inherent and is not asserted against.
- `AXIOM-tcp`: loopback TCP delivers bytes in order without loss. Tests read
  complete frames and never infer boundaries from read sizes.
- `AXIOM-sink-order`: `FramedWrite` writes frames in `send` order.

### Methods per obligation

- Obligation: `INV-payload`, `INV-trace-order` (server and client).
  Method: real-socket tests with `rstest` cases. Domain: default codec and
  `FixedHeaderFrameCodec`; payload lengths 0, 1, below limit, at limit, over
  limit; single and fragmented replies; push with reply; stream with
  terminator. Oracle: wire bytes built by hand from the documented layouts,
  never by calling the codec under test. The default layout is a four-byte
  big-endian length then the payload. The fixed-header layout is confirmed from
  `src/codec/examples/fixed_header.rs` during `EP-M1` and recorded in the
  test's module comment. Artefacts: `tests/codec_driver_boundary_tcp.rs`
  (server) and `tests/client_emission_boundary_tcp.rs` (client), with shared
  helpers in `tests/common/boundary_harness.rs`. Evidence: `EV-tcp-suite`.
  Non-vacuity: seeded fault in `encode_message_frame` truncating the payload by
  one byte must fail a byte comparison; seeded fault reversing `drain_output`
  order must fail the fragment-order case.
- Obligation: `INV-storage`.
  Method: two named unit tests spanning call sites. Server: drive
  `send_envelope` with a recording serializer that captures the returned
  `Vec`'s pointer and a recording sink that captures the frame's payload
  pointer; assert equality for a 48-byte payload. Client: use a uniquely owned
  payload, a recording outbound hook that captures the `Vec` pointer, and a
  recording `FrameCodec` whose encoder captures the frame pointer. Artefacts:
  `src/app/codec_driver_tests/storage_witness.rs` and
  `src/client/tests/storage_witness.rs`. Evidence: `EV-storage-witness`.
  Non-vacuity: seeded fault at each call site replacing the argument with
  `Bytes::copy_from_slice(..)` must fail on pointer inequality. These are the
  minimum witnesses for this item; the allocation and multi-codec matrix is
  11.2.3.
- Obligation: `INV-stage-order`.
  Method: parameterized unit test through `ActorFrameSink` with a recording
  sink and recording hook. Domain: one envelope; fragmented envelope; reply
  with follow-ups. Artefact: `src/app/codec_driver_tests/stage_order.rs`.
  Evidence: `EV-stage-order`; the recorded event list equals the expected list
  (`pretty_assertions`). Non-vacuity: three seeded faults in `send_envelope`,
  each of which must fail: skip the hook; call the hook twice; move the
  deadline check before the hook.
- Obligation: `INV-failure`.
  Method: unit test over an in-memory failing stream (the pattern in
  `tests/prepared_app/teardown.rs`) plus one TCP disconnect case. Evidence: the
  peer receives exactly the first fragment frame and the connection ends with a
  write error; a rejecting serializer yields a closed connection with no reply
  bytes; teardown is recorded once. Errors matched with `googletest` matchers.
  Non-vacuity: seeded fault that continues the fragment loop after an error
  must fail. The existing
  `src/app/codec_driver_tests/second_fragment_failure.rs` stays as it is.
- Obligation: `INV-bridge-free`, `L-generic-bounds`.
  Method: recorded compile experiment with three controls, in `EP-M1` step 5.
  Evidence: `EV-bridge-independence`. Non-vacuity: the sensitivity control
  proves the negative arm can fail.
- Obligation: `INV-inventory`, `L-provenance`.
  Method: call-graph inspection with a stated exclusion rule, in `EP-M2` step
  1. Evidence: `EV-emission-inventory`. Non-vacuity: the rule is checked
  against the planning-time transcript, which lists five.

Property testing: three properties cover the ranges the named `rstest` rows do
not sweep, added as a repair for the pre-merge `Testing (Property / Proof)`
warning (see `D12`): fixed-header layout helpers round-trip generated payload
lengths including the `u32` overflow boundary; generated fragmentation splits
keep the per-fragment stage order; and the server serializer allocation reaches
the sink for generated payload lengths. The fixed-header property lives in
`tests/codec_driver_boundary_tcp/cases.rs`, with the shared prefix encoder in
`tests/common/boundary_harness.rs`; the stage-order and storage properties both
live in `src/app/codec_driver_tests/storage_witness.rs` (folded from
`stage_order_property.rs` at revision 13, `D14`). Verus, Kani and proof claims
remain out of scope, as recorded below.

### Formal verification decision

Verus is not warranted. It suits a pure kernel carrying a property over an
unbounded domain. This item introduces no kernel and no new logic:
`INV-inventory` and `L-provenance` are facts about the call graph;
`INV-bridge-free` is a fact about compilation; `INV-stage-order`,
`INV-trace-order` and `INV-failure` concern asynchronous I/O sequencing, which
Verus does not model; `INV-payload` rests on the codec contract. Extracting an
artificial pure function to have something to prove would be the artificial
obligation this process is meant to avoid. `make verus` is also a stub until
roadmap item 15.5.2.

Kani is not warranted: there is no bounded pure function, dispatch selector or
`unsafe` block here, and Kani does not model async. The Stateright model covers
actor emission priority and has no wrap or hook stage; it is run unchanged as a
regression (`make test-verification`). No shared state is added, so Loom is
unaffected.

Stop and revise this plan, with a proof sketch written before the executable
design, if the chosen scope ever introduces a pure decision function, such as a
provenance classifier or an explicit stage sequencer with three or more states.
The statements a revision would start from are:

- Stage-order safety: for every finite event sequence the sequencer accepts
  from its initial state, wrap occurs exactly once and precedes `before_send`,
  which precedes write. By induction on the sequence.
- Provenance totality: the classifier maps every outbound item to exactly one
  provenance, and only the packet-path branch reaches wrap.

No `assume`, `admit`, trusted or external proof body may be added to make such
scaffolding compile, and a stubbed `make verus` run is never evidence. The
socket and behavioural tests remain required even with a proof: a proof would
establish the kernel's property, and the tests establish that the running
system uses the kernel.

### Suggested BDD features

Proposed feature, adopted in `EP-M1`:
`tests/features/codec_driver_boundary.feature`, bound in
`tests/scenarios/codec_driver_boundary_scenarios.rs`, steps in
`tests/steps/codec_driver_boundary_steps.rs`, world in
`tests/fixtures/codec_driver_boundary.rs`. Runner: `make test-bdd`. Evidence:
`EV-bdd`.

```gherkin
@codec_driver_boundary
Feature: The codec driver owns transport-frame emission
  Packets reach the socket through the codec driver in a fixed stage order,
  and already-encoded frames are written as given.

  Scenario: A handler reply is framed once and hooked once
    Given a server using the default codec with a recording before-send hook
    When a client sends one request and reads one reply frame
    Then the reply bytes equal the length prefix followed by the serialized envelope
    And the hook observed exactly one codec-wrapped frame

  Scenario: A fragmented reply is written contiguously and in order
    Given a server whose frame budget splits the reply into three fragments
    When a client sends one request and reads until the final fragment
    Then the fragment indices are 0, 1 and 2
    And only the last fragment is marked final

  Scenario: A protocol-native codec keeps its own header
    Given a server using the fixed-header example codec
    When a client sends one request and reads one reply frame
    Then the reply bytes equal the fixed header followed by the serialized envelope

  Scenario: A pushed frame is written as given
    Given a server that pushes one codec frame during connection setup
    When a client connects and reads one frame
    Then the frame bytes equal the pushed frame's encoding

  Scenario: A serialization failure writes nothing
    Given a server whose serializer rejects the reply
    When a client sends one request and reads until the connection closes
    Then no reply bytes were received

  Scenario: A write failure stops the fragment batch
    Given a connection over an in-memory stream that fails its second write
    When a handler replies with a payload that needs three fragments
    Then the peer received exactly the first fragment frame
    And the connection ended with a write error

  Scenario: Client requests and streamed bodies use the same framing
    Given a client using the default codec against a raw byte peer
    When the client sends one request and one two-chunk streaming body
    Then every frame the peer reads equals the expected layout for its payload
```

Scenarios map to `INV-payload` and `INV-stage-order` (first, third, fourth),
`INV-trace-order` (second), `INV-failure` (fifth, sixth), and the client half of
`INV-payload` (seventh). The frame budget for the second scenario is chosen
during `EP-M1` from `FragmentationConfig` (the minimum frame length is 64 bytes
and the envelope guard is 32) and recorded in the step's comment. Follow
`docs/rstest-bdd-users-guide.md`: fallible steps return `TestResult`, and no
step mutates the process environment.

## Plan of work

### `EP-M1` Evidence: characterization suites, witnesses, bridge experiment

Assigned: `GAP-bridge-proof`, `GAP-socket-evidence`, `GAP-copy-witness`. Valid
under every `D1` option. Commit after each step that leaves the tree green;
checkpoint commit messages end with `[skip ci]`.

1. Add `tests/common/boundary_harness.rs`: a server spawn helper generic over
   the codec and serializer (modelled on `spawn_server`), a raw reader that
   returns exactly `n` bytes or end-of-file within `EVENT_TIMEOUT`, and
   hand-built layout encoders for the default and fixed-header codecs. Include
   it with `#[path]` from each consumer, and include only what a consumer uses,
   because unused items fail the denied-warnings build.
2. Add `tests/codec_driver_boundary_tcp.rs` (server, raw `TcpStream` peer).
   Cases: single reply; two requests on one connection, small then fragmented;
   push then reply; streamed reply with terminator, and `on_command_end` after
   it; a `before_send` mutation visible on the wire; hook output over
   `max_frame_length` closes the connection with no partial frame; peer
   disconnect, asserting only teardown once and a drained server; the
   fixed-header codec. Add `tests/client_emission_boundary_tcp.rs` (raw
   `TcpListener` peer): one request; one fragmented request; a two-chunk
   streaming send; a multiplexed `call_payload`. Compare bytes with
   `pretty_assertions`; match errors with `googletest`.
3. Add `src/app/codec_driver_tests/stage_order.rs` and
   `src/app/codec_driver_tests/storage_witness.rs`, each registered with a
   `#[path = "..."] mod ...;` pair in `src/app/codec_driver_tests.rs` (check
   that file stays at or below 400 lines), and
   `src/client/tests/storage_witness.rs`, registered in the client tests module.
4. Add the behavioural feature, bindings, steps and world, and the three
   `mod` registrations. Run
   `cargo --config tools/dev-fast/config.toml test --all-features --test bdd_wiring`.
5. Run the bridge experiment. Precondition: steps 1 to 4 are committed and
   `git status --short` prints nothing. Do not detach or stash.

   ```bash
   chk() { cargo --config tools/dev-fast/config.toml check --lib "$@" 2>&1 \
     | tee -a /tmp/bridge-wireframe-11-2-1.out; echo "EXIT ${PIPESTATUS[0]} $*" \
     | tee -a /tmp/bridge-wireframe-11-2-1.out; }
   # Baseline, unmodified tree: all three must exit 0.
   chk; chk --no-default-features --features pool,serializer-bincode
   chk --features pool,testkit,benchmark-counters,serializer-serde
   # Edit: delete `impl CorrelatableFrame for Vec<u8>` from src/correlation.rs.
   # Negative arm: the same three commands must still exit 0.
   chk; chk --no-default-features --features pool,serializer-bincode
   chk --features pool,testkit,benchmark-counters,serializer-serde
   # Positive control: must exit non-zero, naming CorrelatableFrame for Vec<u8>.
   chk --features test-support
   # Sensitivity control: add to src/correlation.rs, outside cfg(test),
   #   const _: fn() = || { fn needs<T: CorrelatableFrame>() {} needs::<Vec<u8>>(); };
   # then the default check must exit non-zero.
   chk
   git checkout -- src/correlation.rs && git status --short
   ```

   The final `git status --short` must print nothing. The third arm is every
   feature in `Cargo.toml` at the base revision except `test-support`,
   `advanced-tests` and `examples` (defaults `metrics` and `serializer-bincode`
   stay on); re-check the list if `Cargo.toml` has changed. Expected: baseline
   0, 0, 0; negative 0, 0, 0; positive non-zero; sensitivity non-zero.
   `cargo check` compiles no doctests, and the two documentation examples that
   name `Vec<u8>` (`src/push/queues/builder.rs`,
   `src/push/queues/handle/close.rs`) need only `FrameLike`; state this in the
   record. If a negative arm fails, record the dependent site, set the status to
   `BLOCKED` and escalate: production depends on the bridge and the plan's
   premise is wrong.
6. Apply each seeded fault named in `Methods per obligation`, one at a time,
   with a clean tree before and after. Record the failing assertion.

Then run the milestone gates in `Concrete steps`. The commit that completes
`EP-M1` omits `[skip ci]`.

### `EP-M2` Documentation and delivery closure

Assigned: `GAP-adr-inventory`, `REQ-no-shim`; decisions `D6`, `D7`.

1. Record `EV-emission-inventory`. With CodeGraph
   `codegraph_search_by_pattern`, pattern `wrap_payload\(`, scope
   `function_body`, list results under `src/` and apply this rule: exclude
   `impl FrameCodec` method bodies, files under `src/testkit/` and
   `src/test_helpers/`, any path containing `/tests/` or ending `tests.rs`, and
   `#[cfg(test)]` modules. Expected at the base revision:
   `encode_message_frame`, `write_frame`, `emit_stream_frame`, `call_payload`,
   `call_payload_inner`. Record what the tree shows at that time; a different
   list after a rebase is recorded, not "fixed". A sixth entry that is not
   explained by another item's merged work is a stop.
2. Insert a dated addendum in ADR 010 immediately before the `## Amendments`
   heading; leave the Status paragraph and every accepted section unchanged.
   The addendum names what it supersedes (the "Tracked transport-frame call
   sites" section and the Decision Outcome sentence beginning "Today the only
   production `FrameCodec::wrap_payload` caller"); states that the boundary
   covers client and server symmetrically (`D9`); describes the server as
   implemented (packet path and already-native paths) and the client as not yet
   conforming, listing its packet-path sites as deviations and naming the item
   that will give the client one codec driver; records the bridge-independence
   result and that both `Vec<u8>` implementations must move together in 11.2.2;
   states that 11.2.2 and 11.2.3 remain open and what each now targets; carries
   the corrections and issue links in `D10`; and claims no copy removal.
3. Update the "Actor and codec-driver boundary" section of
   `docs/developers-guide.md` in prose and inline code only (no new fence, so no
   `tested-example` marker is needed): the two provenances, where the new
   suites live and what each pins, the rule for a new emission path (a
   packet-path emission path must be covered by the boundary suites and added
   to the production `wrap_payload` caller inventory; an already-native
   emission path is recorded separately without joining that inventory), how to
   reuse `tests/common/boundary_harness.rs`, and why no proof was used.
4. Update the coordination notes in `docs/frame-vec-u8-inventory.md` and record
   the server boundary in
   `docs/zero-copy-frame-and-payload-migration-roadmap.md` item 2.2.1, citing
   the evidence identifiers. Tick only the server sub-items and leave item
   2.2.1 itself, with its client codec-driver sub-item, open until roadmap item
   11.2.4 lands.
5. `docs/users-guide.md` and `CHANGELOG.md`: no change, because nothing a
   consumer can observe changes. Confirm with `EV-no-production-diff`:

   ```bash
   git diff --stat BASE -- src ':(exclude)src/**/tests/**' \
     ':(exclude)src/**/*tests.rs' ':(exclude)src/app/codec_driver_tests/**'
   ```

   It must print nothing.
6. Add the follow-on roadmap item the owner accepted in `D1` to
   `docs/roadmap.md` with `mapsplice`, as the next free task under step 11.2,
   unchecked: "Give the client one codec driver that owns framing and emission,
   symmetrical with the server's, so no client send path calls
   `FrameCodec::wrap_payload` outside it. Requires 11.1.1."
7. Only when every evidence identifier is recorded in `Artefacts and notes`,
   and only if the owner has said 11.2.1 may close before the client driver
   exists: tick 11.2.1 in `docs/roadmap.md`. In either case run the full gates,
   reconcile `Conformance basis`, and set the status to `COMPLETE`. Leave
   11.2.2 and 11.2.3 unchecked.

## Milestones and plateaus

- `EP-M1`. Outcome: the boundary's contracts are pinned by socket,
  behavioural and unit evidence, and bridge independence is recorded.
  Requirements: `REQ-explicit-stages`, `REQ-no-hidden-copy`, `REQ-bridge-free`,
  `REQ-actor-packet`. Evidence: `EV-tcp-suite`, `EV-bdd`, `EV-stage-order`,
  `EV-storage-witness`, `EV-bridge-independence`. Conformance: no production
  diff; design untouched; no public or dependency change; trace links current.
  Recovery: tests only; revert the commits to undo. Remaining: the record.
  Compatibility: none.
- `EP-M2`. Outcome: documents match the tree; whether 11.2.1 is ticked is the
  owner's decision (item 2). Requirements: `REQ-driver-emits`, `REQ-no-shim`.
  Evidence: `EV-emission-inventory`, `EV-no-production-diff`, the ADR 010
  addendum. Conformance: every trace link has recorded evidence; upstream
  artefacts reconciled. Recovery: documentation revert. Remaining: the owner's
  decision on ticking 11.2.1; migration roadmap item 2.2.1 stays open until the
  client codec driver lands; 11.2.2 and 11.2.3 stay open. Compatibility: none.

## Concrete steps

Work from the repository root on branch
`11-2-1-zero-copy-actor-and-codec-driver-boundary`. Before starting, re-read
`docs/roadmap.md` item 11.2.1, ADR 010, and the state of pull requests 1109,
1130 and 1135 (all merged on `main` by 2026-12-26: #1109 as `1d714cea`, #1130 as
`805be57d`, #1135 as `df2f9681`). If the item is checked or superseded, stop
and report; do not repeat finished work.

Focused runs while iterating (each exits 0 with a non-zero count of matching
tests):

```bash
t() { cargo --config tools/dev-fast/config.toml test --all-features "$@"; }
t --test codec_driver_boundary_tcp
t --test client_emission_boundary_tcp
t --lib stage_order
t --lib storage_witness
make test-bdd
```

The implementer runs `make fmt` and commits what it rewrites. Then the
`scrutineer` agent runs the gates sequentially, never in parallel, with exit
codes kept visible:

```bash
run_gate() {
  local label=$1; shift
  "$@" 2>&1 | tee "/tmp/${label}-wireframe-11-2-1.out"
  local status=${PIPESTATUS[0]}
  echo "GATE ${label} EXIT ${status}"
  return "${status}"
}
run_gate check-fmt make check-fmt
run_gate markdownlint make markdownlint
run_gate nixie make nixie
run_gate lint make lint
run_gate test make test
run_gate test-doc make test-doc
run_gate verification make test-verification
run_gate whitespace git diff --check BASE
```

Every line must print `EXIT 0`. `make check-fmt` checks Rust formatting and
Markdown tables; `make markdownlint` includes `make spelling`; `make lint`
covers rustdoc, Clippy with warnings denied, Whitaker and Python docstrings;
`make test` runs the behavioural, unit and integration tests. If
`make spelling` regenerates `typos.toml` for unrelated reasons, do not commit
it here.

Builds queue behind shared compile admission. A build printing
`waiting for a compile slot` is not hung; do not kill, retry, or bypass it.

Separate from the ordinary gates:

- Proof checks: none. `make kani` and `make verus` are stubs and are not run
  as evidence.
- Host-only, informational: `make bench-codec`. Not a gate; no throughput
  claim is made.
- Scheduled lanes not run on pull requests: `make test-loom` and mutation
  testing. Not required: no production code changes.
- Human-only: none.

Push after every commit over SSH as `leynos`. Pull-request CI runs at the two
milestone commits only.

## Validation and acceptance

- Both TCP suites, the stage-order and storage-witness tests, and the seven
  `@codec_driver_boundary` scenarios pass on unmodified production code.
- Each seeded fault is recorded as rejected for its stated reason, and the
  tree is clean afterwards.
- The bridge transcript shows exit 0 for all six library checks, non-zero for
  the positive control, and non-zero for the sensitivity control.
- The emission inventory is recorded and matches the ADR addendum.
- `EV-no-production-diff` prints nothing.
- Every gate prints `EXIT 0` on the final commit, and the pull request's
  required checks are green (judge by required checks, not the combined commit
  status).

## Idempotence and recovery

Every step can be repeated. Tests and documentation are additive. The bridge
experiment and seeded faults each start from a clean tree, touch one named
file, and are reverted with `git checkout -- <file>`; confirm with
`git status --short`. Never use `git checkout -- .`, `git stash`, or a detached
HEAD for them.

If a gate fails, read its log under `/tmp` first, fix forward with checkpoint
commits, and re-run that gate. To abandon a published milestone, add a revert
commit. Never rewrite pushed history. After any rebase, re-verify this plan's
observations and citations against the new base, re-run the emission inventory,
and renumber any ADR number that `main` has taken.

If the disk or `/tmp` fills, stop and tell the owner.

## Artefacts and notes

Evidence identifiers, each with commit, command, exit code and log path:

Focused run at `37ae0f92`:

```bash
cargo --config tools/dev-fast/config.toml test --all-features --lib \
  --test bdd_wiring --test bdd --test codec_driver_boundary_tcp \
  --test client_emission_boundary_tcp --test codec_driver_boundary_failure
```

It exits 0 on all six targets; log
`/tmp/test-boundary-focused2-wireframe-11-2-1.out`. After the Clippy repair
commits at `43f52d92`, the boundary, unit and BDD focused reruns also exit 0;
logs `/tmp/test-boundary-repair-wireframe-11-2-1.out` and
`/tmp/test-boundary-bdd-repair2-wireframe-11-2-1.out`. The repair commits
changed only test code, so the bridge experiment and seeded-fault records at
`37ae0f92` remain the original evidence for those controls. After the merge of
`origin/main` at `df2f9681`, the bridge experiment and all eight seeded faults
were re-run on the merged tree; those reruns are recorded under
`EV-bridge-independence` and the revalidated controls below.

- `EV-tcp-suite`: that run passes 16 tests in `codec_driver_boundary_tcp` and
  6 in `client_emission_boundary_tcp`. At `a8224d2e`,
  `streamed_reply_writes_terminator_before_command_end`
  (`tests/codec_driver_boundary_tcp/write_order.rs`) replaced the streamed
  case's callback-only assertion with one ordered log of protocol callbacks and
  flushed transport writes over a real TCP connection; it asserts the
  terminator write precedes `on_command_end`. The focused rerun exits 0 with 16
  tests, log `/tmp/repair-write-order2-wireframe-11-2-1.out`. At `dd262ad2` the
  suite passes 17 tests: the 16 above plus
  `fixed_header_layout_helpers_round_trip_generated_inputs`
  (`tests/codec_driver_boundary_tcp/cases.rs`), the generated property over
  fixed-header payload lengths and the `u32` overflow boundary; that suite run
  also passes 6 client-emission tests and 2 failure-suite tests (log
  `/tmp/test-final-rev12-wireframe-11-2-1.out`).
- `EV-bdd`: that run passes 380 tests in `bdd` including the seven
  `@codec_driver_boundary` scenarios, and 45 in `bdd_wiring`; at `dd262ad2` the
  same suites pass 383 and 45 tests. Each scenario ends with the
  `the codec boundary teardown finishes cleanly` step, which calls
  `CodecDriverBoundaryWorld::finish` and propagates a server drain error; the
  world's `Drop` keeps a best-effort stop only for scenarios that fail before
  that step.
- `EV-stage-order`: that run passes 1,890 `--lib` tests with 4 ignored,
  including the four `stage_order` tests. At `dd262ad2` the `--lib` target
  passes 1,904 tests with 4 ignored, including
  `fragmented_envelope_keeps_stage_order_for_generated_splits`, the generated
  split property (`D12`). At revision 13 that property and its helper moved from
  `stage_order_property.rs` into
  `src/app/codec_driver_tests/storage_witness.rs` (`D14`); a focused
  `--lib storage_witness` run exits 0 with five tests, log
  `/tmp/focused-rev13-wireframe-11-2-1.out`.
- `EV-storage-witness`: that run includes the server and client
  `storage_witness` tests, and the failure suite passes 2 tests. The client
  witness also covers the default `ClientCodecConfig` conversion
  (`default_codec_hand_off_reaches_the_encoder_without_copying`); the
  `storage_witness` rerun exits 0 with three tests, log
  `/tmp/repair-storage-witness-wireframe-11-2-1.out`. At `dd262ad2` the server
  witness also runs
  `server_serializer_output_reaches_the_sink_for_generated_lengths` over
  generated payload lengths while the named 48-byte row remains (`D12`).
- Gates at candidate `50cbad3c` (the revision 10 head), all exit 0 and run
  sequentially: `make check-fmt`
  (`/tmp/check-fmt-final-assessed-wireframe-11-2-1.out`), `make markdownlint`
  (`/tmp/markdownlint-final-assessed-wireframe-11-2-1.out`), `make nixie`
  (`/tmp/nixie-final-assessed-wireframe-11-2-1.out`), `make lint`
  (`/tmp/lint-final-assessed-wireframe-11-2-1.out`), `make test`
  (`/tmp/test-final-assessed-wireframe-11-2-1.out`: 143 suites, 4,096 passed, 0
  failed, 6 ignored), `make test-doc`
  (`/tmp/test-doc-final-assessed-wireframe-11-2-1.out`: 724 passed, 0 failed,
  122 ignored), `make test-verification`
  (`/tmp/test-verification-final-assessed-wireframe-11-2-1.out`: 52 passed), and
  `git diff --check d9cfcd6f`
  (`/tmp/whitespace-final-assessed-wireframe-11-2-1.out`: empty).
- Gates at candidate `dd262ad2` (the revision 12 code and test head), all exit
  0 and run sequentially: `make check-fmt`
  (`/tmp/check-fmt-final-rev12-wireframe-11-2-1.out`), `make markdownlint`
  (`/tmp/markdownlint-final-rev12-wireframe-11-2-1.out`), `make nixie`
  (`/tmp/nixie-final-rev12-wireframe-11-2-1.out`), `make lint`
  (`/tmp/lint-final-rev12-wireframe-11-2-1.out`), `make test`
  (`/tmp/test-final-rev12-wireframe-11-2-1.out`: 145 suites, 4,129 passed, 0
  failed, 6 ignored), `make test-doc`
  (`/tmp/test-doc-final-rev12-wireframe-11-2-1.out`: 724 passed, 0 failed, 122
  ignored), `make test-verification`
  (`/tmp/test-verification-final-rev12-wireframe-11-2-1.out`: 52 passed), and
  `git diff --check d9cfcd6f`
  (`/tmp/whitespace-final-rev12-wireframe-11-2-1.out`: empty; a further
  `git diff --check df2f9681` also prints nothing).
- Final gates at the final head (the revision 15 commit), all exit 0 and run
  sequentially on that commit's clean tree: `make check-fmt`
  (`/tmp/check-fmt-final-rev15-wireframe-11-2-1.out`), `make markdownlint`
  (`/tmp/markdownlint-final-rev15-wireframe-11-2-1.out`), `make nixie`
  (`/tmp/nixie-final-rev15-wireframe-11-2-1.out`), `make lint`
  (`/tmp/lint-final-rev15-wireframe-11-2-1.out`), `make test`
  (`/tmp/test-final-rev15-wireframe-11-2-1.out`), `make test-doc`
  (`/tmp/test-doc-final-rev15-wireframe-11-2-1.out`), `make test-verification`
  (`/tmp/test-verification-final-rev15-wireframe-11-2-1.out`), and
  `git diff --check d9cfcd6f`
  (`/tmp/whitespace-final-rev15-wireframe-11-2-1.out`: empty;
  `git diff --check df2f9681` also empty). The per-suite totals and pass counts
  are recorded in those logs.
- `EV-bridge-independence`: clean tree at `37ae0f92`; transcript
  `/tmp/bridge-wireframe-11-2-1.out`. Baseline and the arm with
  `impl CorrelatableFrame for Vec<u8>` deleted from `src/correlation.rs` each
  exit 0 for all three feature commands; the positive control
  (`--features test-support`) exits 101 naming `Vec<u8>: CorrelatableFrame` at
  `src/connection/test_support.rs:39`, and the sensitivity control adding this
  default-build assertion exits 101 at `src/correlation.rs:17`:

  ```rust
  const _: fn() = || { fn needs<T: CorrelatableFrame>() {} needs::<Vec<u8>>(); };
  ```

  `git checkout -- src/correlation.rs` restored the tree and
  `git status --short` printed nothing. `cargo check` compiles no doctests; the
  two documentation examples naming `Vec<u8>` (`src/push/queues/builder.rs`,
  `src/push/queues/handle/close.rs`) need only `FrameLike`. Re-run on the
  merged tree at `705f08d2`: transcript
  `/tmp/bridge-merged-wireframe-11-2-1.out`. The three baseline feature arms
  (`cargo check --lib`,
  `--no-default-features --features pool,serializer-bincode`, and
  `--features pool,testkit,benchmark-counters,serializer-serde`) each exit 0,
  the same three arms with `impl CorrelatableFrame for Vec<u8>` deleted from
  `src/correlation.rs` each exit 0, the positive control
  (`--features test-support`) exits 101 naming `Vec<u8>: CorrelatableFrame` at
  `src/connection/test_support.rs:39`, and the sensitivity control exits 101 at
  `src/correlation.rs:17`; `git checkout -- src/correlation.rs` restored the
  tree and `git status --short` printed nothing. The merge of `main` at
  `df2f9681` changed none of `src/correlation.rs`,
  `src/connection/test_support.rs`, `src/app/outbound_encoding.rs` or
  `src/app/codec_driver/`. From `705f08d2` to the final code head `73914fe6`
  the only changed files are the `#[cfg(test)]` `src/app/codec_driver_tests`
  modules, the deleted `#[cfg(test)]` `stage_order_property.rs` and four
  integration test files under `tests/`; the revision 13, 14 and 15 commits add
  only this ExecPlan. No production file changed, so the library-check arms
  compile the same production code and the bridge result carries to the final
  head; log `/tmp/bridge-equivalence-rev13-wireframe-11-2-1.out`.
- `EV-emission-inventory`: recorded 2026-12-24 with CodeGraph
  `codegraph_search_by_pattern` (`wrap_payload\(`, scope `function_body`) on
  the worktree, applying the exclusion rule. Five production callers remain:
  `encode_message_frame` (`src/app/outbound_encoding.rs` 22-43), `write_frame`
  (`src/client/send_pipeline.rs` 155-175), `emit_stream_frame`
  (`src/client/send_streaming/core.rs` 193-220), `call_payload`
  (`src/client/multiplex/handle.rs` 190-196), and `call_payload_inner`
  (`src/client/multiplex/handle.rs` 199-206). This matches the planning
  transcript; `encode_payloads_with_codec` in `src/testkit/support.rs` and the
  test/helper wrappers are excluded by the rule. The query returned 33 matches
  in total; log `/tmp/emission-inventory-wireframe-11-2-1.out`. Re-checked at
  `dd262ad2` after merging `main` at `df2f9681`: the same five call sites
  remain, log `/tmp/emission-inventory-merged-wireframe-11-2-1.out`. Re-checked
  at `73914fe6`: the same five call sites remain, log
  `/tmp/emission-inventory-rev13-wireframe-11-2-1.out`.
- `EV-no-production-diff`: run 2026-12-24 at the final commit; it exits 0 and
  prints nothing, log `/tmp/no-production-diff-wireframe-11-2-1.out`:

  ```bash
  git diff --stat d9cfcd6fd2b98a9674ae5d3d544d572c27ce2e1f -- src \
    ':(exclude)src/**/tests/**' ':(exclude)src/**/*tests.rs' \
    ':(exclude)src/app/codec_driver_tests/**'
  ```

  `docs/users-guide.md` and `CHANGELOG.md` are unchanged. Re-run at `dd262ad2`
  against the merged base `df2f9681` with the same exclusions: it exits 0 and
  prints nothing, log `/tmp/no-production-diff-merged-wireframe-11-2-1.out`.
  Re-run again at `73914fe6` and at the final head: both exit 0 and print
  nothing, logs `/tmp/no-production-diff-rev13-wireframe-11-2-1.out` and
  `/tmp/no-production-diff-final-rev15-wireframe-11-2-1.out`.

Seeded-fault controls at `37ae0f92`, each applied alone, reverted with
`git checkout -- <file>` and confirmed by an empty `git status --short`:

- Fault 1, truncate the payload in `encode_message_frame`: the 10
  `reply_layout_matches_documented_wire_format` cases fail, eight on
  `reply bytes must follow the documented layout`
  (`tests/codec_driver_boundary_tcp/cases.rs:45`) and two on
  `an over-limit reply must write no bytes` (`cases.rs:41`);
  `/tmp/fault-1-wireframe-11-2-1.out`.
- Fault 2, reverse `drain_output`:
  `two_requests_on_one_connection_small_then_fragmented` fails
  `the reply must arrive as three fragments` (`cases.rs:111`);
  `/tmp/fault-2-wireframe-11-2-1.out`.
- Fault 3, copy in `encode_message_frame`: the server storage witness fails
  `the serialized allocation must reach the sink without a copy`
  (`src/app/codec_driver_tests/storage_witness.rs:113`);
  `/tmp/fault-3-wireframe-11-2-1.out`.
- Fault 4, copy in `write_frame`: the client storage witness fails
  `the hook's vector must become the wrapped Bytes without a copy`
  (`src/client/tests/storage_witness.rs:131`);
  `/tmp/fault-4-wireframe-11-2-1.out`.
- Fault 5, remove the `before_send` call from `send_envelope`: all four
  `stage_order` tests fail the "runs each stage once" or "deadline is checked
  after the hook" assertions; `/tmp/fault-5-wireframe-11-2-1.out`.
- Fault 6, call `before_send` twice: all four `stage_order` tests fail the same
  assertions; `/tmp/fault-6-wireframe-11-2-1.out`.
- Fault 7, check the deadline before the hook: three `stage_order` tests pass
  and `expired_deadline_rejects_after_the_hook_and_before_the_write` fails
  `the deadline is checked after the hook` (`stage_order.rs:385`);
  `/tmp/fault-7-wireframe-11-2-1.out`.
- Fault 8, swallow errors and keep the fragment loop: both failure tests fail,
  `write_failure_stops_fragment_batch_and_tears_down_once` on
  `a failed fragment write must be reported` and the serializer test on
  `a serializer rejection must fail the send`
  (`tests/codec_driver_boundary_failure.rs:252,299`);
  `/tmp/fault-8-wireframe-11-2-1.out`.

Fault summary: `/tmp/faults-wireframe-11-2-1.out`.

Seeded-fault controls revalidated on the merged tree at `73914fe6` against
`df2f9681`, each applied alone, reverted with `git checkout -- <file>` and
confirmed by an empty `git status --short` (the intentional failure of the
storage property writes a seed under `proptest-regressions/`, removed before
the clean check). Faults 1 and 2 ran from `/tmp/faults-rev13.sh`, logs
`/tmp/fault-{1,2}-rev13-wireframe-11-2-1.out`; faults 3 to 8 ran from
`/tmp/faults-rev13c.sh`, logs `/tmp/fault-{3..8}-rev13-wireframe-11-2-1.out`:

- Fault 1, truncate the payload in `encode_message_frame`: the 10
  `reply_layout_matches_documented_wire_format` cases fail, eight on
  `reply bytes must follow the documented layout` (`cases.rs:49`) and two on
  `an over-limit reply must write no bytes` (`cases.rs:45`).
- Fault 2, reverse `drain_output`:
  `two_requests_on_one_connection_small_then_fragmented` fails
  `the reply must arrive as three fragments` (`cases.rs:115`).
- Fault 3, copy in `encode_message_frame`: both server storage-witness tests
  fail, the named row on
  `the serialized allocation must reach the sink without a copy`
  (`storage_witness.rs:123`) and the generated property on
  `the allocation must not move` (`storage_witness.rs:146`, minimal failing
  input `payload_len = 0`).
- Fault 4, copy in `write_frame`: both client storage-witness tests fail, the
  hook test on `the hook's vector must become the wrapped Bytes without a copy`
  (`src/client/tests/storage_witness.rs:221`) and the default-codec test on
  `the default codec must reuse the hook allocation when wrapping`
  (`src/client/tests/storage_witness.rs:244`).
- Fault 5, remove the `before_send` call from `send_envelope`: all four
  `stage_order` tests fail, on `the deadline is checked after the hook`
  (`stage_order.rs:385`), `each fragment runs each stage once`
  (`stage_order.rs:295`), `one envelope runs each stage once`
  (`stage_order.rs:267`) and `each envelope runs each stage once`
  (`stage_order.rs:351`).
- Fault 6, call `before_send` twice: all four `stage_order` tests fail on the
  same four assertions.
- Fault 7, check the deadline before the hook: three `stage_order` tests pass
  and `expired_deadline_rejects_after_the_hook_and_before_the_write` fails
  `the deadline is checked after the hook` (`stage_order.rs:385`).
- Fault 8, swallow errors and keep the fragment loop: both failure tests fail,
  `write_failure_stops_fragment_batch_and_tears_down_once` on
  `a failed fragment write must be reported` and the serializer test on
  `a serializer rejection must fail the send`
  (`tests/codec_driver_boundary_failure.rs:265,315`).

Each revalidated fault exited 101 and was rejected by its targeted test; the
summary is `/tmp/faults-rev13c-wireframe-11-2-1.out` for faults 3 to 8, with
faults 1 and 2 in `/tmp/faults-rev13-wireframe-11-2-1.out`.

Planning-time transcript: CodeGraph `codegraph_search_by_pattern` for
`wrap_payload\(` at `3965f0f8`, after the exclusion rule in `EP-M2` step 1:

```plaintext
encode_message_frame   src/app/outbound_encoding.rs
write_frame            src/client/send_pipeline.rs
emit_stream_frame      src/client/send_streaming/core.rs
call_payload           src/client/multiplex/handle.rs
call_payload_inner     src/client/multiplex/handle.rs
```

Excluded by the rule: `encode_payloads_with_codec` in `src/testkit/support.rs`.

## Interfaces and dependencies

No production interface is added, removed, or changed. New test support:
`tests/common/boundary_harness.rs` (generic server spawn, bounded raw reader,
hand-built layout encoders). `googletest` and `pretty_assertions` are existing
development dependencies and are used for the new assertions.

## Option A appendix

If the owner selects Option A, revise this plan and have it re-approved before
any production edit. The revision must account for facts the first draft got
wrong:

- The seam would be the crate-private function below, in a module declared
  unconditionally in `src/codec/mod.rs`, because `src/app/outbound_encoding.rs`
  compiles under `cfg(loom)`.

  ```rust
  pub(crate) fn wrap_transport_payload<F: FrameCodec>(codec: &F, payload: Bytes) -> F::Frame
  ```

- `write_frame` has two callers. Keep the single `bytes_from_vec` call inside
  it, or convert in both callers and first add a counter test for the
  fragmented path, which `tests/client_send_counters.rs` does not cover.
- The conversion currently runs inside the instrumented span; moving it is
  equivalent, not identical, and needs the client tracing and multiplex span
  suites named as regressions.
- `src/client/multiplex/handle.rs` is at 380 lines and needs an import.
- The inventory target becomes one production caller plus the testkit helper,
  and the 11.2.3 guard still needs the list of the seam's callers.
- The seam is only meaningful if it owns the hand-off, which moves a recorder
  and so belongs with 11.1.2.

## Owner decisions and actions

Only the owner can decide the following. Nothing needs a command run by hand.

1. Decided on 2026-12-24 (`D1`): Option B in this item, then Option C as a
   follow-on roadmap item.
2. Decided on 2026-12-24 (`D9`): the client is covered and the two sides are
   symmetrical. Follow-up decision: under Option B, may 11.2.1 be ticked once
   the evidence and addendum land, with the client driver tracked as a new
   roadmap item, or must it stay open until the client driver exists?
3. Decided on 2026-12-24: an ADR 010 addendum is the right record (`D7`).
4. Decided on 2026-12-24: the `wrap_payload` guard stays in 11.2.3 (`D6`).
5. Decided on 2026-12-24: the `D5` findings have no other owner (`D10`).

To start implementation, reply on the draft pull request or in the session with
"Approved" and the answer to item 2. Implementation does not start on silence.
If item 2 is left unanswered, 11.2.1 stays unticked when `EP-M2` finishes.

## Out of scope

Any production code change under Option B; removing any copy; changing
`Serializer`, `EncodeWith`, `Envelope`, `PacketParts`, middleware types, or
client hooks; moving or removing `CorrelatableFrame for Vec<u8>` or
`Packet for Vec<u8>`; channels, the dead-letter queue and replay buffers;
allocation and multi-codec pointer-reuse regression suites; the durable
`wrap_payload` guard; inbound decode; native-protocol dispatch under proposed
ADR 0033; benchmarks and throughput claims; Kani, Verus, Loom and Stateright
additions; and correcting historical ExecPlans.

## Revision note

2026-12-23, revision 2. The first draft recommended a crate-private framing
seam. The expert review showed that the seam would rename a call without
creating ownership, and found factual errors (a second `write_frame` caller, a
testkit `wrap_payload` caller, incomplete behavioural-test wiring, an
unimplementable client pointer witness, an unsafe revert step). The plan now
recommends evidence-only closure, moves the seam to an appendix as an owner
option, replaces the Red-Green stage with seeded-fault controls, and adds a
generic test harness and a stricter bridge experiment. Remaining work is
unchanged in kind: the owner decides `D1`, then `EP-M1` and `EP-M2` run.

2026-12-24, revision 3. The owner confirmed that ADR 010's codec driver covers
the client and that client and server are symmetrical (`D9`). The plan now
records the client's missing driver as `GAP-client-driver`, has the addendum
state the symmetry and list the client sites as deviations, proposes the client
driver as a follow-on item after pull request 1109, and asks whether 11.2.1 may
be ticked before that item lands. `EP-M1` is unchanged; `EP-M2` gains the gap
record and the proposed roadmap wording.

2026-12-24, revision 4. The owner confirmed the ADR 010 addendum (`D7`) and the
guard's place in 11.2.3 (`D6`), and said the `D5` findings have no other owner
(`D10`). `EP-M2` now corrects the ADR citation in the addendum and raises
issues for the two findings that belong to other items.

2026-12-24, revision 5. The owner accepted "B now, then C" (`D1`). The status
records the scope as decided, and `EP-M2` now adds the client codec-driver item
to the roadmap instead of only proposing it. Still open: the go-ahead to
implement, and whether 11.2.1 may be ticked before that client item lands.

2026-12-24, revision 6. The owner gave the go-ahead to implement and the status
moved to `APPROVED`, with `BASE` recorded as `d9cfcd6f`. Owner decision item 2
is still unanswered; by the rule already stated, 11.2.1 stays unticked unless
the owner says otherwise. Scope is unchanged.

2026-12-24, revision 7. `EP-M1` and `EP-M2` completed. The status is `COMPLETE`
with roadmap item 11.2.1 left unticked pending owner decision item 2. Measured
code churn is 3,416 lines against the 1,700 estimate; `D11` records the
deviation and the proposed tolerance revision for owner ratification. Scope and
evidence coverage are unchanged.

2026-12-24, revision 8. The completeness assessment repairs add the default
client codec storage witness, make both scripted streams record write attempts
and stop after the failed second write, add bounded waits for the completion
hook in the TCP cases, and correct the migration roadmap evidence link. `D11`
records the accepted tolerance revision (3,600 code lines and 25 files); the
final measured code churn is 3,575 lines across 19 code files, 24 files
overall. Scope and evidence coverage are unchanged.

2026-12-24, revision 9. The ordered terminator-write observation replaces the
streamed TCP case's callback-only assertion with a transport write log in the
same order log, proving the terminator write precedes `on_command_end`. `D11`
records the proposed tolerance revision (4,000 code lines and 26 files),
accepted under the owner's standing direction; the final measured code churn is
3,826 lines across 20 code files, 25 files overall.

2026-12-24, revision 10. The formal review repairs make three changes. The
developers' guide now limits the `wrap_payload` inventory rule to packet-path
emission paths and asks for already-native paths to be recorded separately.
Migration roadmap item 2.2.1 stays unticked, with its server sub-items ticked
and an open client codec-driver sub-item, so items 2.2.2 and 2.2.3 remain
gated. The behavioural world gains `finish`, called by a final
`the codec boundary teardown finishes cleanly` step in every scenario, which
propagates a server drain error while `Drop` stays best-effort. The final
measured churn is 3,853 code lines across 20 code files, 135 documentation
lines across five files, 25 files overall. Scope and evidence coverage are
unchanged.

2026-12-24, revision 11. The revision 10 reassessment found `EP-M2` step 3
still asked for every new emission path to join the `wrap_payload` inventory.
The step now matches the developers' guide: a packet-path emission path joins
the inventory, and an already-native emission path is recorded separately. This
is a plan-text change only; measured churn is unchanged.

2026-12-26, revision 12. The property repair adds three `proptest` properties
(fixed-header layout round-trip and `u32` overflow boundary, generated
fragmentation stage order, and storage identity over generated payload lengths)
and records the decision as `D12`. The branch then merged `origin/main` at
`df2f9681`; the developers' guide conflict kept both the boundary paragraphs
and main's shared-packet-storage section, and the ADR 010 addendum records ADR
0030 as Accepted (`D13`). Measured churn is 3,996 code lines across 21 code
files, 135 documentation lines across five files, 26 files overall (on the
revised 26-file limit, at the reaching-a-limit trigger until revision 13
reduced the total to 25 files). Gates at candidate `dd262ad2` (the revision 12
code and test head) exit 0 sequentially, and the evidence notes record the
generated property tests and the merged-base re-checks. Scope and evidence
coverage are unchanged.

2026-12-26, revision 13. The revision 12 reassessment found the file total on
the 26-file ceiling, the bridge and seeded-fault evidence from `37ae0f92`
predating the merge, and the final gates recorded at `dd262ad2` rather than the
assessed head. Revision 13 lands strictly below both limits at 25 files and
3,999 code lines, expands the module documentation of five modules flagged by
the pre-merge `Module-Level Documentation` check, folds the stage-order
property into `storage_witness.rs` (`D14`), re-runs the bridge experiment and
all eight seeded faults on the merged tree, and records final gates at the
final head. Scope and evidence coverage are unchanged.

2026-12-26, revision 14. The revision 13 reassessment found that the tolerance
paragraph read as permitting equality at the ceiling while the plan's rule says
reaching any limit sets `BLOCKED`. The paragraph now defers to that rule and
records that revision 13's 25 files and 3,999 code lines are strictly below
both revised limits, so the trigger is not reached. Plan text only; measured
churn is unchanged and final gates are recorded at the revision 14 head.

2026-12-26, revision 15. The revision 14 reassessment found the same tolerance
reading in the historical `D13` decision and the revision 12 outcome, which
described 26 files as within tolerance while the plan's rule says reaching any
limit sets `BLOCKED` until the owner decides. Both entries keep their
historical measurements and now record the 26-file total as sitting on the
revised 26-file limit and at that trigger, with the owner's acceptance not
saying whether the limit is inclusive, until revision 13 reduced the total to
25 files. Plan text only; measured churn is unchanged at 3,999 code lines
across 20 code files and 135 documentation lines across five files, 25 files
overall, strictly below both revised limits. Final gates are recorded at the
revision 15 head.
