# Implement native frame metadata and reply context for Hotline and Modbus toy servers (21.1.1)

This ExecPlan (execution plan) is a living document. The sections `Constraints`,
`Tolerances`, `Risks`, `Progress`, `Surprises & discoveries`, `Decision log`,
`Outcomes & retrospective`, `Conformance basis`, and `Verification plan` must
be kept up to date as work proceeds.

Status: APPROVED 2026-12-24 (owner approved implementation; OD1, OD2 and OD4
decided; OD3 and OD5 to OD8 at their recorded defaults)

Branch: `21-1-1-hotline-modbus-frame-metadata-and-reply-context`

Roadmap item: `21.1.1` in `docs/roadmap.md`.

## Purpose / big picture

Wireframe is a Rust framework for implementing clients and servers for binary
wire protocols that somebody else specified. Today every server built on it
must translate its protocol into a framework-shaped message called `Envelope`: a
`u32` route number, an optional `u64` correlation number and a byte payload,
encoded with the `bincode` serializer. A protocol whose header does not fit
that shape has to squeeze itself through it. The `mxd` Hotline server does so
today: its codec parses a native 20-byte header, re-encodes it as a bincode
`Envelope`, and later unwraps that envelope and parses the payload a second
time to write the reply.

After this change, a protocol author writes an *adapter*: a small value that
receives one complete native frame, says what should happen (dispatch a request
to the application, send a control frame, or close), and later turns the
application's result into native reply frames. The adapter keeps whatever it
needs to address the reply in a *reply context* that it alone defines. No
`Envelope`, serializer, numeric route or integer cast is involved.

Two runnable toy servers prove the boundary with one public API:

- A Modbus TCP toy. A client sends
  `00 00 00 00 00 06 01 03 00 00 00 02` (transaction 0, unit 1, read two
  holding registers from address 0) and receives
  `00 00 00 00 00 07 01 03 04 00 00 00 00`. A request for an unsupported
  function receives an exception reply whose function code has its high bit
  set, with the transaction and unit identifiers copied unchanged.
- A Hotline toy. After the 12-byte `TRTP HOTL` handshake, a login transaction
  with identifier 1 receives a direct reply with the same identifier, the reply
  marker set and type zero, while a server notification carries identifier 1
  from an independent per-connection counter. Neither is rewritten.

Existing `Envelope` applications keep working. The one deliberate change for
them is the type of the server: `WireframeServer` loses four type parameters
(see decision D2), which only affects code that names the full server type.

This plan closes roadmap item 21.1.1. It does not deliver the full-duplex
driver, configurable framing, byte reservations or the finished standalone toy
servers; those are later items that require this one.

## Constraints

- Implementation begins only after the user explicitly approves this plan.
  OD1, OD2 and OD4 in `Decision log` are decided. OD3 and OD5 to OD8 stand at
  their recorded defaults unless the owner says otherwise.
- Production code under `src/` must contain no protocol-specific parser and no
  branch on a protocol name. All Hotline and Modbus code lives in the new
  unpublished crate `crates/wireframe-toys` (decision D8) and reaches Wireframe
  through public APIs only.
- The new public boundary must not require `Envelope`, `PacketParts`, a
  `Serializer`, bincode traits, a numeric route, or an `Option<u64>`
  correlation value, in any trait bound or signature.
- A framework-local operation ticket is never a wire identifier. It has no
  integer conversion and no numeric accessor.
- A peer's declared length alone must not authorize allocation (terms of
  reference constraint C2). The driver, not the adapter, enforces inbound and
  outbound byte caps.
- Do not pull later roadmap work forward: no configurable length-framing
  library (21.1.2), no raw-peer scripting harness (21.1.3), no declarative
  decoding (21.1.4), no reservation kernel or byte budgets (21.2.1), no
  full-duplex actor (21.2.2), no `mxd` migration (21.2.3), and no Agent Client
  Protocol, Domain Name System or memcached fixtures (21.7.2, 21.8.7).
- Do not create a second server, accept loop or test harness. Toys are hosted
  by `WireframeServer` and started in tests through
  `wireframe_testing::spawn_wireframe_server`.
- No compatibility machinery: the crate is `0.4.0-alpha1`, so the server type
  changes in one step with every caller updated together. No aliases, facade
  types or deprecated entry points.
- Repository rules in `AGENTS.md` bind every file: at most 400 lines per code
  file; a `//!` comment on every module; rustdoc with examples on public items;
  `thiserror` enums at library boundaries; no `expect`, `unwrap`, indexing or
  `allow` attributes; no in-process environment mutation in tests;
  en-GB-oxendict spelling. `clippy.toml` caps functions at four arguments and
  70 lines, and `dylint.toml` caps cognitive complexity at 9.
- Formal proofs must not contain `assume`, `admit`, external bodies or trusted
  annotations. An unproved lemma stays as prose in this plan or in the design
  record until it is proved.
- Accepted sections of existing Architectural Decision Records (ADRs) are not
  rewritten. Changes are dated addenda that name the superseded text.
- Completed ExecPlans, and the historical records they describe, are not
  edited.
- Authorized new dependencies: `insta` as a development dependency only
  (subject to OD5). `googletest`, `pretty_assertions`, `rstest`, `rstest-bdd`,
  `proptest` and `trybuild` are already present. No other dependency may be
  added.
- Leave the roadmap checkbox for 21.1.1 unticked until milestone `EP-M8`
  records its evidence.

## Tolerances (exception triggers)

On 2026-12-27 the owner approved delivery in PR #1137, including the milestone
overruns, with revised ceilings of 16,000 net code lines and 250 files. These
replace the original code and file triggers below for this PR. The
configuration and documentation limits remain unchanged.

Comparison base: `git merge-base origin/main HEAD`. It was `3965f0f8` at
drafting and moved to `1d714cea` when `main` advanced by four commits and was
merged into the branch on 2026-12-24; the code counts below are for the
branch-owned work and are unchanged by that merge. Counts are net lines
(additions minus deletions). This ExecPlan file is excluded from every count,
as are `Cargo.lock`, `typos.toml` (generated by `make spelling`) and `insta`
snapshot files (`*.snap`, generated). Classify by purpose: Rust sources, Verus
proofs, Gherkin features, fixture data and Makefile recipes are code;
`Cargo.toml`, `lading.toml`, `.config/nextest.toml` and workflow files are
configuration; Markdown outside `docs/execplans/` is documentation.

```plaintext
Working directory: repository root
git diff --numstat "$(git merge-base origin/main HEAD)" -- \
  ':!docs/execplans' ':!Cargo.lock' ':!typos.toml' ':!*.snap'
```

Estimate by milestone, from the survey in `Context and orientation`: `EP-M1`
300, `EP-M2` 250, `EP-M3` 1,500, `EP-M4` 1,500, `EP-M5` 1,300, `EP-M6` 1,400,
`EP-M7` 350; total about 6,600 net lines of code. The three most comparable
earlier plans each exceeded their first code budget by a factor of 1.5 to 2.4
because they omitted typed errors, negative controls and per-item rustdoc. This
estimate counts those explicitly, so the contingency is 30% rather than 100%.

- Code: stop and escalate above 8,500 net lines in total, or when any single
  milestone exceeds its estimate above by more than 40%.
- Configuration: stop and escalate above 150 net lines.
- Documentation: stop and escalate above 1,400 net lines.
- Files: stop and escalate above 120 non-ExecPlan files changed.
- Interface: stop and escalate if a public API change is needed beyond the
  `wireframe::adapter` module, the `NativeApp` builder, and the
  `WireframeServer`/`AppFactory` change in D2; or if any existing public item
  other than those must change its signature.
- Dependencies: stop and escalate if any dependency other than `insta` is
  needed.
- Architecture: stop and escalate if the native path cannot reuse the shared
  connection lifecycle (publication, setup, lending, finalization) and would
  need its own; if the `EP-M0` probe shows the server change touching more than
  30 Rust files; or if the adapter trait needs a serializer or `Envelope` bound.
- Proof: stop and escalate if a Kani harness exceeds 8 GiB or 20 minutes, or
  if a Verus lemma needs an assumption this plan does not list as an axiom.
- Iterations: stop and escalate if a focused test still fails after five
  distinct fixes.
- Ambiguity: stop and present options if a roadmap or Request for Comments
  (RFC) sentence admits two readings that change a public signature.

Each category is enforced independently. Spare capacity in one does not offset
another.

## Risks

- Risk: the server type change (D2) breaks inference for existing closures or
  two blanket `FactoryResult` implementations become incoherent. Severity:
  high. Likelihood: medium. Mitigation: `EP-M0` probe compiles the change
  against the whole workspace before any other work; `EP-M1` and `EP-M2` land
  it alone, validated by the unchanged existing suite.
- Risk: the interim serial driver is treated as permanent and pinned by tests,
  making roadmap 21.2.2 fight it. Severity: high. Likelihood: medium.
  Mitigation: ADR 034 names it interim, lists every shipped capability it
  lacks, and names 21.2.2 as its replacement; ordering tests are labelled as
  serial-driver properties (D5).
- Risk: the adapter trait changes again at 21.2.2 (unsolicited output, a
  recovery action, byte charges). Severity: medium. Likelihood: high.
  Mitigation: accepted and recorded (D6); enums are `#[non_exhaustive]`; the
  handler receives one extensible context value.
- Risk: code size overruns as in earlier plans. Severity: medium. Likelihood:
  high. Mitigation: per-milestone budgets; each milestone is a separately
  reviewable pull request (OD8).
- Risk: Verus is not installed on the development host and no proof exists in
  the repository yet, so the first proof may cost more than estimated or rot
  because Continuous Integration (CI) does not run it. Severity: medium.
  Likelihood: medium. Mitigation: the repository already delegates installation
  and runs to the pinned `rust-prover-tools`, and `leynos/chutoro` is a worked
  example of the same wiring with real proofs (D12); `EP-M0` installs Verus and
  runs a trivial proof before any design depends on it. The owner has decided
  the proof stays (OD2), so a failure blocks the plan and is not a silent
  deferral. CI coverage remains with roadmap 15.1.5 (OD3).
- Risk: a Kani harness over the ledger is intractable. Severity: low.
  Likelihood: low. Mitigation: fixed-capacity slot array, capacity 3, one
  symbolic operation per harness; measured-intractable protocol in
  `Verification plan`.
- Risk: the pinned nightly deprecates `AtomicU64::fetch_update` in favour of
  `try_update`, while an older Loom offered only `fetch_update`. Severity: low.
  Likelihood: low. Mitigation: the lockfile resolves Loom 0.7.3, whose atomics
  expose `try_update`, so the generation counter uses one compare-exchange
  update under both builds and `make check-loom-warnings` passes.
- Risk: a root development dependency on `crates/wireframe-toys` (which
  depends on the root crate) confuses the `lading` publish tool or the
  feature-gate script. Severity: medium. Likelihood: low. Mitigation: `EP-M0`
  checks both; `lading.toml` gains an exclusion as it has for the other
  internal crates.
- Risk: real-socket tests flake under host saturation. Severity: medium.
  Likelihood: medium. Mitigation: no fixed short receive timeouts; tests wait
  on the peer's bytes or on `ServerShutdown`, bounded only by a generous
  `#[timeout]`.

## Progress

- [x] (2026-12-23 20:52Z) Reconnaissance, protocol research, design-panel
  review and initial draft completed.
- [x] (2026-12-24) Owner decided OD1 (accepted), OD2 (keep the proof, using
  `rust-prover-tools` with `leynos/chutoro` as the worked example) and OD4
  (accepted). Plan revised: D12 added.
- [x] (2026-12-24) Explicit approval to implement recorded by the owner;
  OD3, OD5, OD7 and OD8 left at their recommended defaults.
- [x] (2026-12-24) `EP-M0` feasibility probe run on a scratch branch and
  recorded in `Artefacts and notes`; prototype deleted and the scratch branch
  never pushed.
- [x] (2026-12-24) `EP-M1` connection spawner hosts an erased connection
  service. Evidence: `ConnectionService` and the sealed `ServerApplication`
  prepare path; existing suite passes.
- [x] (2026-12-24) `EP-M2` `WireframeServer` hosts any server application.
  Evidence: `WireframeServer<F, T = (), S = Unbound>`; migration note and
  updated pass fixtures; `make test` and `make test-ui` pass.
- [x] (2026-12-24) `EP-M3` adapter contract and settlement ledger, proved
  within bounds. Evidence: property test, four Kani harnesses with 15 covers
  satisfied, and the UI ticket fixture.
- [x] (2026-12-24) `EP-M4` serial native driver, hosted and fault-tested.
  Evidence: `tests/native_driver/*`, including the fault-script property test.
- [x] (2026-12-24) `EP-M5` runnable Modbus TCP toy passes independent
  fixtures. Evidence: `crates/wireframe-toys` Modbus tests, binary smoke test
  and BDD scenarios.
- [x] (2026-12-24) `EP-M6` runnable Hotline toy passes independent fixtures.
  Evidence: Hotline fixtures and BDD scenarios plus `same_api.rs`.
- [x] (2026-12-24) `EP-M7` unbounded settlement proof and its production
  bridge. Evidence: `make run-verus` reports 24 verified, 0 errors; trust audit
  reports 5 files, 0 trusted items.
- [x] (2026-12-24) `EP-M8` documentation, decision records and roadmap closure.
  Evidence: ADR 034, dated ADR addenda, RFC 0003 outcome note, guides,
  changelog, roadmap 21.1.1 ticked, and stale-claim search reviewed.
- [x] (2026-12-27) Owner accepted ADR 034 and approved the revised limits
  and single PR. Both toy compile-fail fixtures passed the focused trybuild
  run. The merge with main disambiguates the malformed-header step.
- [x] (2026-12-28) Validated `10b3fc26` against `fb5c8019`. All 20 local
  gates, 39 native driver tests and the local CodeScene comparison passed. The
  CLI review of the eight-file repair reported no findings. Hosted build, Rust
  1.95, package, CodeScene and CodeQL checks passed.
- [x] (2026-12-28) Marked PR #1137 ready for review. All ten inline threads
  from the first formal review are resolved. Local and hosted checks passed on
  `752821c4` against `5c50c23b` (250 files and 15,864 net code lines). The plan
  assessment confirmed the setup precedence and operation ownership repairs and
  located all three framing diagnostics in the grouped fixture.
- [ ] Complete formal review of the published revision, merge PR #1137 and
  verify the integration workflows on the landing commit.

## Surprises & discoveries

- Observation: `make kani`, `make kani-full` and `make verus` are placeholders
  that print `FORMAL-SKIP:` and succeed. No `#[kani::proof]` harness and no
  `verus/` directory exist. Evidence: `Makefile` targets `kani` and `verus`;
  `scripts/formal-stub.sh`. Impact: this plan would add the repository's first
  harness and first proof, overlapping unticked roadmap items 15.3.1 and 15.5.2
  (OD2, OD3).
- Observation: the prover tooling the owner pointed to is already wired in.
  `tools/rust-prover-tools/REF` pins `leynos/rust-prover-tools` at `74b3faf3`,
  and `make install-kani`, `make check-kani-version`, `make install-verus` and
  `make run-verus` delegate to it. At that pin `prover-tools verus run` accepts
  a repeated `--proof-file`, and `prover-tools audit trust` reports what a
  proof's sources ask the verifier to accept. Evidence: `Makefile` lines 119 to
  126 and 357 to 367; `prover-tools --help` run at the pinned ref on
  2026-12-24. Impact: `EP-M7` adds a proof file and a Makefile list, not
  tooling (D12).
- Observation: the developers' guide reserves `verus/wireframe_proofs.rs` for
  roadmap 15.5.2. Evidence: `docs/developers-guide.md`, formal tooling section.
  Impact: this plan's proof is the self-contained root file
  `verus/native_settlement.rs`, leaving that path free (D12).
- Observation: RFC 0003 says the handler-visible field set is wholly open
  under issue 1014, but ADR 0031 has shipped `ConnectionView` with connection
  identifier, peer address, preamble and lent setup value. Evidence:
  `src/app/connection_view.rs`. Impact: only native-request fields remain open;
  an RFC outcome note and an ADR 0031 addendum record this.
- Observation: RFC 0008 says its harness foundation "lands first, alongside
  the first RFC 0003 adapter toy", while roadmap 21.1.3 requires 21.1.1.
  Impact: this plan follows the roadmap and uses the shipped 17.3.3 harness
  with plain `tokio::net::TcpStream` peers.
- Observation: the gap survey pins `mxd` at `e0dbf2b`, RFC 0003 at `ff8df8d`.
  The envelope round trip was confirmed at `ff8df8d` in
  `src/wireframe/codec/frame.rs`. Impact: none on scope; noted for the owner.
- Observation: memcached appears in RFC 0003's acceptance text but in no
  roadmap item. Impact: out of scope here; raised as OD6.
- Observation: "Hotline"-named fixtures in `wireframe_testing` describe a
  fixed-header example layout, not the Hotline transaction header. Impact: the
  toy defines the real 20-byte header itself and does not reuse them.

- Observation (EP-M0): the server collapse compiles against the whole
  workspace, and closures still infer the factory type. Evidence: the probe
  branch reduced `WireframeServer` to three parameters, `AppFactory` gained
  `type App`, and changed about twenty Rust files. Impact: the stop condition
  of more than 30 Rust files is not met; EP-M1 and EP-M2 proceed.
- Observation (EP-M0): `cargo kani --harness NAME --exact` matches nothing
  unless the harness name is fully qualified. Evidence: the probe harness in
  module `verification` succeeded as
  `verification::verify_issue_preserves_invariant` (329 checks, 1.17 s
  verification, about 46 s wall under
  `systemd-run --user --scope -p MemoryMax=8G`) and failed as the bare name.
  Impact: the Makefile recipe uses fully qualified names.
- Observation (EP-M0): the pinned Verus release runs on its bundled Z3 solver
  and accepts `--no-cheating` through `--extra-arg=--no-cheating`; repeated
  `--proof-file` arguments are accepted. Evidence: `make install-verus` and a
  ten-line probe proof verified with no `prover-tools z3 install`. Impact: no
  separate Z3 installation is needed.
- Observation (EP-M0): `prover-tools audit trust` exists only at the pinned
  commit, not in the older `prover-tools` on `PATH`, and requires the proof
  path to be inside the repository root. Evidence: invoking it through
  `uv tool run --python 3.14 --from
  "git+https://github.com/leynos/rust-prover-tools.git@74b3faf3..."`
  reported zero trusted items for a clean probe and one trusted item naming the
  `assume` line for a second probe. Impact: EP-M7 invokes the pinned tool and
  records its output.
- Observation (EP-M0): the lifecycle cut compiles for a non-envelope frame
  (`PublishedConnection<()>`), and a `NativeHandler` future borrowing the
  connection view is `Send`. Evidence: the shared skeleton and the native
  driver compile with `ConnectionDriver<C, (), W>`. Impact: D3 and the `Send`
  choice in D5 stand.

- Observation (EP-M7): the pinned Verus release supports ordinary file modules
  inside `verus!`, so the proof was split into `verus/native_settlement/`
  submodules to honour the 400-line file limit. Explicit imports and
  `pub proof fn` declarations keep `prover-tools audit trust` at zero trusted
  items. Evidence: `make run-verus` reports 24 verified, 0 errors and the audit
  reports 5 files, 0 trusted items. Impact: `verus/native_settlement.rs`
  remains the single `VERUS_PROOF_FILES` entry point (D12 revised).
- Observation (EP-M4): the driver shutdown fault needs the connection stop
  path over an in-memory duplex stream, which the server-facing public API did
  not expose. `doc(hidden)` test-support seams
  `PreparedNativeApp::handle_connection_with_shutdown` and
  `PreparedNativeApp::handle_connection_with_drain` (with the `ConnectionDrain`
  handle, feature `test-support`) close that gap; production callers keep using
  `handle_connection_result` or the server. The drain test uses `PendingWrite`,
  an instrumented transport that reports the reply write pending and signals
  the test, so the drain is requested only after a pending write is observed.
- Observation (EP-M2): collapsing the server type parameters removes the
  defaulted application parameters that previously let `WireframeServer<_>`
  constrain an unannotated `WireframeApp::default()` in two pass trybuild
  fixtures. Evidence: `tests/ui/server_from_app.rs` and
  `tests/ui/server_factory_forms.rs` failed with `E0284`. Impact: both fixtures
  now name the application or factory type, and the migration guide records
  that callers must annotate an otherwise unconstrained application type.
- Observation (EP-M3): Kani 0.67.0 bundles rustc 1.93.0-nightly, below the
  workspace `rust-version = "1.95"`, so `make kani` failed before compiling
  with "rustc 1.93.0-nightly is not supported by the following packages".
  Evidence: `~/.kani/kani-0.67.0/rustc-version` and the `make kani` output.
  Impact: `tools/kani/VERSION` is upgraded to 0.68.0 (bundled rustc
  1.100.0-nightly). The pinned `rust-prover-tools` registry still carries a
  stale quickinstall digest for the 0.68.0 frontend asset (it expects
  `26d0c41bc091bfbfe64064659143d97cf14e374e0cc8638dc35f6fb082c5494d`, while
  GitHub reports
  `c258e108cea5045e266d89ba39db88372544a60f9ace61a22c9e394c6c8f723f`), so
  `make install-kani` fails its digest check; the verified official 0.68.0
  assets were installed directly and `make check-kani-version` and all four
  harnesses pass.
- Observation (EP-M2/M4): `wireframe::adapter` and its server-facing impls are
  compiled under `cfg(loom)` too; gating the `server` imports and impls with
  `#[cfg(not(loom))]` keeps the Loom API-surface build compiling, matching the
  existing gating of `server` and `client`.

## Decision log

Design decisions made in this plan:

- D1. Decision: add a public module `wireframe::adapter` holding the contract
  (`NativeAdapter`, `NativeFraming`, `NativeHandler`, actions, sinks, tickets,
  typed errors) with no dependency on `app::Envelope`, `serializer` or
  `message`. Rationale: RFC 0003 requires the boundary to be usable without a
  serializer; a separate module makes that a compile-time fact. Rejected:
  extending `FrameCodec`, whose single `Frame` type and payload-centric methods
  encode the assumptions being removed. Date/Author: 2026-12-23, planning agent.
- D2. Decision: host native applications on `WireframeServer` by collapsing
  its four application type parameters. `AppFactory` gains an associated
  `type App: ServerApplication` (sealed), giving
  `WireframeServer<F, T = (), S = Unbound>`. Land it as two prefactors: an
  internal, non-breaking erasure (`EP-M1`), then the public change (`EP-M2`).
  Rationale: the roadmap forbids a second runtime or harness, and the shipped
  harness accepts only a `WireframeServer`. Measured blast radius: the
  parameter list `Ser, Ctx, E, Codec` appears on 110 lines in 17 files, 12 of
  them Rust sources. Doing it now avoids reworking harness generics again in
  21.1.3 and avoids coupling a breaking change to the riskier 21.2.2. Rejected:
  (F) hosting through the raw-phase hand-over, which needs a dummy
  `WireframeApp` factory (a compulsory envelope in spirit), drops the preamble
  and receives no drain signal; (G) no hosting, with each toy owning an accept
  loop, which is a second harness in miniature; (H) recasting the `Envelope`
  path as an adapter, which is the eventual single runtime but far beyond this
  item. Accepted by the owner (OD1) on 2026-12-24. Date/Author: 2026-12-23,
  planning agent after panel review.
- D3. Decision: cut the shared lifecycle at `process_connection`
  (`src/app/inbound_handler/mod.rs`), not at `ConnectionRuntime::run`. The
  protocol-neutral skeleton (publish the connection, run setup with close and
  drain preemption, arm the finalizer, run a processing future under
  `catch_unwind`, finalize, report) becomes generic over the processing future.
  Rationale: the connection identifier is allocated only by
  `publish_connection`; cutting lower would give native handlers
  `connection_id() == None` and no close control. Date/Author: 2026-12-23,
  planning agent after panel review.
- D4. Decision: reply-context ownership is a single non-cloneable record,
  `Pending { ticket, context }`, created when an action is accepted (not when
  it is dispatched) and stored in a table owned by the lifecycle shell, outside
  the cancellable processing future. It is consumed by exactly one of
  `NativeAdapter::complete` (may write output) or `NativeAdapter::abandon`
  (cannot write: it receives no sink). The ledger is marked before the adapter
  is called. Rationale: the panel showed that issuing tickets at dispatch lets
  later actions' contexts vanish on a mid-list error, and that one `settle`
  method with a runtime-rejecting sink turns a well-meaning adapter into a
  contract error on every disconnect. Date/Author: 2026-12-23, planning agent
  after panel review.
- D5. Decision: the 21.1.1 driver is serial and interim. One operation is in
  flight per connection; reads do not progress while a handler runs. It races
  the whole loop, including writes, against the connection's shutdown and drain
  signals, as the shipped runtime does. A handler is cancelled by dropping its
  future; its context is then abandoned with cause `Cancelled`. A handler panic
  is not caught per operation: it unwinds the processing future, the shell
  abandons every pending context, teardown runs, and the panic is re-raised so
  the spawner counts it once, exactly as today. This answers RFC 0003's open
  decision on `Send` and cancellation: every associated type is
  `Send + 'static`, the adapter and handler are `Send + Sync`, adapter state is
  `Send` only. Date/Author: 2026-12-23, planning agent after panel review.
- D6. Decision: ship only reachable contract surface. No `TimedOut` or
  `Recovered` cause, no recovery action, no unsolicited-output method, and no
  byte-charge hook. Enums that will grow are `#[non_exhaustive]`. The trait is
  therefore expected to change at 21.1.2 (recoverable decode), 21.2.1 (byte
  charges) and 21.2.2 (unsolicited output, deadlines); the crate is pre-1.0.
  Rationale: two reviewers objected to untested public variants; one asked for
  an `announce` method now, which no 21.1.1 driver path could exercise. The
  dissent is recorded here. Date/Author: 2026-12-23, planning agent after panel
  review.
- D7. Decision: framing is a separate value from the adapter, and uses
  Wireframe-owned `NativeDecoder`/`NativeEncoder` traits rather than
  `tokio_util::codec`. A decoder error is always "malformed input"; transport
  errors arise only in the driver's own reads and writes. The driver owns the
  read buffer and enforces `FrameLimits`. Rationale: RFC 0003 keeps
  delimitation separate from semantic decoding, RFC 0006 needs a recoverable
  decode outcome that `Decoder` cannot express, and the driver cannot tell
  malformed input from transport failure through one error type. Date/Author:
  2026-12-23, planning agent after panel review.
- D8. Decision: toy protocol code lives in a new unpublished workspace member
  `crates/wireframe-toys`, with binaries `modbus-tcp-toy` and `hotline-toy`.
  Rationale: about 1,400 lines that four later roadmap items must extend cannot
  live as `#[path]` includes from `examples/`; a separate crate proves "public
  APIs only" by construction and gives subprocess tests `CARGO_BIN_EXE_*`.
  Precedent: `crates/wireframe-verification`. Accepted by the owner (OD4) on
  2026-12-24. Date/Author: 2026-12-23, planning agent after panel review.
- D9. Decision: formal methods are applied to one object only, the settlement
  ledger. Kani proves an inductive step on the production ledger; a property
  test checks it against an independent reference model; a separate
  fault-script property test establishes exactly-once settlement in the
  *driver*, where ownership actually carries it; Verus proves the unbounded
  trace theorem on an abstract model whose abstraction relation the Kani
  harness checks step by step. Everything else (codecs, diagnostics, hosting
  plumbing) uses ordinary tests. Rationale and dissent are in
  `Verification plan`. Date/Author: 2026-12-23, planning agent after panel
  review.
- D10. Decision: the five consumer-fixture criteria are applied through their
  Hotline and Modbus equivalents. Rationale: roadmap 21.1.1 states them
  protocol-neutrally and defers Agent Client Protocol qualification to 21.8.7;
  roadmap 21.2.3 itself speaks of "applicable Hotline equivalents".
  Date/Author: 2026-12-23, planning agent.
- D11. Decision: handler-set status must come from the handler. The Modbus
  exception code and the Hotline error code are fields of the handler's
  completion value; the adapter only encodes them. Date/Author: 2026-12-23,
  planning agent after panel review.
- D12. Decision: the Verus proof is built and run through the pinned
  `rust-prover-tools`, following the layout of `leynos/chutoro` (read at
  `682f4444`). Adopted from that example:
  - One root proof entry point, `verus/native_settlement.rs`, in the manner of
    chutoro's `verus/session_refresh.rs`. It is not
    `verus/wireframe_proofs.rs`, which roadmap 15.5.2 owns. Revision
    (2026-12-24): the model, lemmas and negative control live in
    `verus/native_settlement/` submodules so every file stays within the
    400-line limit; `VERUS_PROOF_FILES` still names the root file.
  - A module header titled "What is proved, and what is trusted", stating that
    the proof is of an independent model, giving the abstraction relation, and
    naming the Kani harnesses and tests that tie the model to production.
  - If OD3 stands, `make verus` runs a `VERUS_PROOF_FILES` list as repeated
    `--proof-file` arguments, so roadmap 15.5.2 appends its file to the list.
  - The trust inventory is taken with `prover-tools audit trust`, alongside
    the text search already planned.

  Not adopted: chutoro's Kani harness manifest and checker binary
  (`tools/kani/harnesses.toml`, `kani_suite`), which is machinery for a much
  larger harness set; this plan adds four, run by exact name. Not assumed:
  chutoro pins Verus `0.2026.01.30.44ebdee` and relies on its bundled Z3
  solver, while this repository pins `0.2026.05.24.ecee80a`, so `EP-M0`
  establishes whether a separate `prover-tools z3 install` is needed. No shell
  wrapper is added. Rationale: owner direction on OD2. Date/Author: 2026-12-24,
  planning agent.
- D13. Decision: a native session that ends on a `NativeSessionError`
  increments `wireframe_native_session_terminations_total` under a fixed
  `error_class` label and logs the same label on the termination warning,
  including the `ResourceExhausted { kind: SessionGenerations }` failure
  returned before the adapter opens. Rationale: reviewers asked that
  native-path error rates be observable without parsing error text; the label
  vocabulary is the one the error enum already defines. Clean close and
  cancellation increment no series. A `doc(hidden)` test-support
  `NativeApp::with_generation_source` seam injects exhaustion
  deterministically. Date/Author: 2026-12-24, implementation agent after
  CodeRabbit pre-merge review.
- D14. Decision: close the four completeness and proof assessment findings in
  the implementation rather than in documentation alone:
  1. The inbound byte cap counts bytes a decoder consumes into its own state
     for the frame in progress, so an incremental decoder cannot exceed the
     cap, and end of stream with consumed bytes or buffered bytes is a
     truncated frame. Because the driver resets the count when it receives a
     frame, the `NativeDecoder` contract requires bytes past the yielded frame
     to stay in the driver buffer; a decoder holding bytes for a later frame
     would hide them from both the cap and the end-of-stream check.
  2. `NativeDriver::release_pending` catches a panic from `adapter.abandon`,
     reports one torn-state error event for the remaining contexts and stops
     calling the torn adapter, then re-raises the caught panic; the shared
     lifecycle catches a panic from `ConnectionDriver::finish`, still finalizes
     teardown, and re-raises the processing panic when there is one (otherwise
     the cleanup panic, including an abandonment panic with clean processing).
  3. The Kani harnesses assert the exact `issue` and `settle` transitions, the
     returned ticket and the successful settle generation, with a symbolic
     runtime limit and a symbolic ledger generation; every success and
     failure must match the outcome and error class the abstract model
     predicts, the snapshot includes the runtime limit
     (the model's `cap`) and the ledger generation, and the close harness
     compares the complete state before and after `close`. Each mutation named
     in the Verification plan was run and observed to fail.
  4. The generation source fails closed at exhaustion through a counter type
     that accepts an arbitrary start for boundary tests.
  5. The EP-M4 drain test uses an instrumented transport that deterministically
     reports the reply write pending and signals the test before the drain is
     requested, through a test-support drain seam on `PreparedNativeApp`.
  Rationale: each finding identified a real gap between the plan's contract and
  the shipped code; fixing the code keeps the contract honest. Date/Author:
  2026-12-24, implementation agent after CodeRabbit assessments.
- D15. Decision: close-path degradation and Hotline handshake rejection are
  observable and tested at the boundary:
  1. `src/adapter/driver/shutdown.rs` captures the flush and shutdown results.
     Each `Err` logs a `warn!` with `stage = "native_shutdown"`, the
     `operation` (`flush` or `shutdown`) and the `io::ErrorKind` as a bounded
     `error_kind` label, never the error text. An expired close grace logs at
     `warn!` with the same stage and `grace_ms`, and increments the unlabelled
     `wireframe_native_close_grace_expiries_total` counter.
  2. `tests/native_driver/close_observability.rs` drives the shut-down path
     over transports that fail or stall only the write half, including a
     shutdown that stalls after a successful flush, asserting the warnings, the
     counter, and that a clean close warns nothing. The metrics-disabled
     feature-gate consumer pins the counter name.
  3. `crates/wireframe-toys/tests/hotline_handshake_rejection.rs` sends bad
     magic, an unsupported version and an unsupported sub-version, asserting
     an independent eight-byte `TRTP\x00\x00\x00\x01` literal rather than
     the production constant, no trailing session bytes and a warning naming
     the decoder's reason; bypassing `HotlineHandshake::validate` fails all
     three cases.
  Rationale: CodeRabbit's pre-merge Testing and Observability rows named the
  Hotline rejection branches as untested and the shutdown errors as silent and
  the grace expiry as debug-only. Date/Author: 2026-12-25, implementation agent
  after CodeRabbit pre-merge review.
- D16. Decision: the new public compile-time contracts have trybuild coverage
  and native termination logging never renders peer-derived error text:
  1. `tests/ui/` gains compile-fail fixtures for every new public
     `#[non_exhaustive]` type (`Action`, `CloseMode`, `Disposition`,
     `AbandonCause`, `ResourceKind`, `AdapterContractError`,
     `NativeSessionError`, `NativeConfigError`, `Decoded`,
     `NativeRequestContext`, `HotlineFrameError`, `ModbusFrameError`) and for
     the public `#[must_use]` additions on `NativeLimits`, `NativeApp`,
     `FrameLimits`, `NativeFraming`, `Operation`, `NativeRequestContext`,
     `ConnectionDrain` and both toys. `NativeRequestContext` has private
     fields, so its fixture pins the non-exhaustive error codes `E0638` and
     `E0639` rather than a privacy-only diagnostic. Each adapter vocabulary
     type has its own single-error fixture (`CloseMode`, `Disposition`,
     `AbandonCause`, `Action`, `ResourceKind`, `AdapterContractError`,
     `NativeSessionError`, `NativeConfigError`) because a multi-function
     fixture's `E0004` errors can be emitted in nondeterministic order. All
     are registered in `register_native_adapter_fixtures` in
     `tests/compile_error.rs`; the two test-support seams are registered
     under `#[cfg(feature = "test-support")]`.
  2. `record_session_termination` logs only `error_class`, never the error
     itself, because decoder, adapter and transport errors can carry
     peer-derived text. `NativeSessionError` implements `Debug` by hand so
     framework logs that use `?error` (including `report_outcome` and the
     spawner's `connection task error`) render only the class, the contract
     variant or the `io::ErrorKind`; `Display` keeps the source chain for
     callers. `tests/native_driver/peer_log_safety.rs` holds
     `a_decoder_error_naming_peer_bytes_does_not_log_them` and
     `lifecycle_log_warning_keeps_peer_bytes_out`, and the
     `session_error_debug_omits_source_text` unit test uses a peer sentinel to
     pin both.
  Rationale: CodeRabbit's saved pre-merge Testing (Compile-Time / Ui) row and
  its completeness assessment at `ddb45128` asked for compile-fail coverage of
  the new attributes and for the termination warning to be shown safe against
  peer-derived bytes. Date/Author: 2026-12-26, implementation agent after
  CodeRabbit pre-merge review.

Decisions only the owner can make. Each has a recommended default; the plan
assumes the default unless told otherwise.

- OD1. Accept the breaking `WireframeServer` and `AppFactory` change (D2) in
  this item? Decided 2026-12-24: accepted.
- OD2. Keep the Verus proof (`EP-M7`) in this item? Decided 2026-12-24: keep
  the proof. The owner directed that it use `leynos/rust-prover-tools`, with
  `leynos/chutoro` as the worked example (D12). Two of three reviewers had
  recommended deferring it to phase 15; that advice is not followed.
- OD3. Replace the `make kani` and `make verus` placeholders with real runs
  of the artefacts this plan adds? Default: yes, leaving `make kani-full` and
  the CI jobs of roadmap 15.1.5 untouched. Roadmap 15.3.1 and 15.5.2 would then
  extend, not create, those targets. A CI job for Verus stays with roadmap
  15.1.5; chutoro's `verus-proofs` job is the template for it.
- OD4. Create the unpublished crate `crates/wireframe-toys` (D8)? Decided
  2026-12-24: accepted.
- OD5. Add `insta` for the diagnostic-rendering matrix? Default: yes, scoped
  to that one use. One reviewer preferred checked-in expected files.
- OD6. Memcached is named in RFC 0003 acceptance but owned by no roadmap
  item. Raise a roadmap item or strike it from the RFC? Not needed to start.
- OD7. Add a third-party Modbus client as a test-only oracle? Default: no.
  Hand-authored vectors from the specification are the independent source.
- OD8. Deliver as one pull request per milestone, with the roadmap box ticked
  only by the last? Default: yes.

Actions only the owner can take: approve this plan; accept ADR 034 (its status
moves from Proposed to Accepted only on the owner's word); mark each draft pull
request ready and merge it; change OD3 or OD5 to OD8 from their defaults.

## Outcomes & retrospective

All eight milestones completed on 2026-12-24. The implementation adds
`wireframe::adapter`, the shared connection lifecycle hosting change, the
serial native driver, the unbounded settlement proof, and the unpublished
`crates/wireframe-toys` crate with runnable Modbus TCP and Hotline toy servers.
Delivered in the single pull request opened for this plan, as directed by the
implementation request; OD8's proposed one-pull-request-per-milestone default
was not used.

Conformance check at closure:

- Requirements assigned by roadmap item 21.1.1 are met: the adapter contract
  and ledger, Modbus TCP and Hotline toys passing hand-authored fixtures and
  identifier property tests, shared lifecycle hosting, bounded Kani proofs and
  the unbounded Verus proof are all present and exercised by the gates below.
- The owner accepted ADR 034 on 2026-12-27. The implementation matches its
  decision. The interim serial driver limitations are recorded there and in the
  developers' guide.
- Upstream assumptions: the Kani 0.67.0 assumption was falsified because its
  bundled rustc 1.93.0-nightly is below the workspace's
  `rust-version = "1.95"`. The pin moved to Kani 0.68.0 and all harnesses pass;
  see Surprises for the stale `prover-tools` quickinstall digest that blocks
  `make install-kani` on the 0.68.0 frontend. The server-collapse inference
  discovery (`E0284` in two pass fixtures) is recorded in the migration guide
  and Surprises. No other upstream assumption changed.
- Public interface and dependencies: the new surface is `wireframe::adapter`,
  the `NativeApp` builder, and the planned `WireframeServer`/`AppFactory`
  collapse. One additional `doc(hidden)`, `test-support`-gated seam,
  `PreparedNativeApp::handle_connection_with_shutdown`, exists for driver
  shutdown tests, and `NativeApp::with_generation_source` (`test-support`,
  `doc(hidden)`) injects generation exhaustion for the observability test.
  `insta` is the only new dependency and is development-only.
- Trust boundary and wire format: the existing envelope path keeps its frame
  codec, serialization and correlation wire format. The native path adds
  independent inbound/outbound frame types and byte caps; no proof contains a
  trust annotation.
- Trace links are current: roadmap 21.1.1, ADR 034, RFC 0003, the ExecPlan and
  the guide anchors referenced by this plan resolve.
- Reconciliation with RFC 0003: the RFC keeps its proposed status and records
  an "Implementation outcome" section. Connection identity and lent setup state
  are provided through the existing ADR 0031 `ConnectionView`; the native
  request field set is adapter-chosen. Hotline keeps its 20-byte transaction
  header rather than reusing the fixed-header example fixtures. The RFC's
  memcached mention remains out of scope for this roadmap item.
- Reconciliation with the terms of reference: the toys are binary protocol
  codecs, clients and servers; no graphical or layout functionality entered the
  project, and protocol-specific parsing stays outside `src/`.
- Budget tolerances were exceeded: about 10.3k net code lines against the 8,500
  line stop threshold, and about 186 non-ExecPlan files against the 120-file
  threshold, mainly from hand-authored fixtures, trybuild fixtures, property
  and fault-script tests, the proof split and the toys crate. No escalation
  occurred during implementation because the work was already integrated; this
  is recorded here for review. Disposition: recorded for the owner at review;
  the plan's tolerances treat these overruns as an exception trigger, and this
  record is the escalation. On 2026-12-27 the owner accepted the overruns and
  consolidated delivery under OD8. Against main at `fb5c8019`, the revised
  fixtures and diagnostics bring the total to 15,270 net code lines in a change
  spanning 246 files. Configuration accounts for 59 net lines and documentation
  for 919.

Gate transcript on the tree after the assessment repairs (2026-12-24, outputs
captured under `/tmp`):

```plaintext
make check-fmt                    pass (172 Markdown files unchanged, Rust fmt pass)
make markdownlint                 pass (spelling gate pass, 0 issues in 172 files)
make nixie                        pass (Mermaid diagrams validated)
make lint                         pass (rustdoc, Clippy, Whitaker, python docs,
                                  yamllint, actionlint)
make test                         pass (4154 passed, 0 failed, 6 ignored, 153 binaries)
make test-bdd                     pass (380 passed, 0 failed)
make test-ui                      pass (trybuild fixtures, connector UI, loom surface)
make test-doc                     pass (727 passed, 0 failed, 122 ignored)
make test-wireframe-testing       pass (198 passed, 0 failed)
make test-verification            pass (45 unit, 4 actor, 2 harness, 1 doctest)
make test-documentation-contracts pass (141 + 159 passed, 2 ignored)
make test-workflow-contracts      pass (657 passed)
make test-release-scripts         pass (266 passed)
make test-feature-gate            pass
make test-pool-no-metrics         pass
make check-loom-warnings          pass (both Loom configurations with -Dwarnings)
make unsafe-boundary              pass
make formal-pr                    pass (Kani 0.68.0: 828/4, 739/6, 860/1, 758/6 checks
                                  passed with all covers; Verus: 24 verified, 0 errors)
```

Gate transcript on the merged tree at `ad771b01` (after merging `main` at
`1d714cea`, outputs captured under `/tmp`):

```plaintext
make fmt                          pass
make check-fmt                    pass (174 Markdown files unchanged, Rust fmt pass)
make markdownlint                 pass (spelling gate pass, 0 issues in 174 files)
make nixie                        pass (Mermaid diagrams validated)
make lint                         pass (rustdoc, Clippy, Whitaker, python docs,
                                  yamllint, actionlint)
make test                         pass (4185 passed, 0 failed, 6 ignored)
make test-bdd                     pass (383 passed, 0 failed)
make test-ui                      pass (trybuild fixtures, connector UI, loom surface)
make test-doc                     pass (727 passed, 0 failed, 122 ignored)
make test-wireframe-testing       pass (198 passed, 0 failed)
make test-verification            pass (45 unit, 4 actor, 2 harness, 1 doctest)
make test-documentation-contracts pass (141 + 159 passed, 2 ignored)
make test-workflow-contracts      pass (660 passed)
make test-release-scripts         pass (266 passed)
make test-feature-gate            pass
make test-pool-no-metrics         pass
make check-loom-warnings          pass (both Loom configurations with -Dwarnings)
make unsafe-boundary              pass
make formal-pr                    pass (Kani 0.68.0: 828/4, 739/6, 860/1, 758/6 checks
                                  with all covers and six unreachable checks each;
                                  Verus: 24 verified, 0 errors)
```

Gate transcript on the final tree at closure (before merging `main`, outputs
captured under `/tmp`):

```plaintext
make check-fmt                    pass (172 Markdown files unchanged, Rust fmt pass)
make lint                         pass (rustdoc, Clippy, Whitaker, python docs,
                                  yamllint, actionlint)
make test                         pass (4136 passed, 0 failed, 6 ignored)
make test-bdd                     pass (380 passed, 0 failed)
make test-ui                      pass (trybuild fixtures, connector UI, loom surface)
make test-doc                     pass (727 passed, 0 failed)
make test-wireframe-testing       pass (198 passed, 0 failed)
make test-feature-gate            pass
make test-verification            pass (45 unit, 4 actor, 2 harness, 1 doctest)
make test-documentation-contracts pass (141 + 159 passed, 2 ignored)
make markdownlint                 pass (0 issues in 172 files)
make nixie                        pass (Mermaid diagrams validated)
make kani                         pass (4 harnesses, 15 covers satisfied)
make run-verus                    pass (24 verified, 0 errors)
prover-tools audit trust          pass (5 files, 0 trusted items)
rg "assume|admit|external_body" verus  no matches
rg "Envelope|bincode|Serializer" src/adapter  only module documentation comments
rg -ni "hotline|modbus" src        only pre-existing comments/examples
```

## Context and orientation

Inspected base revision: `3965f0f8` on `origin/main`. Relocate any symbol with
the CodeGraph tool (`codegraph_symbol_search`) or `rg -n '<symbol>' src`.

### How a connection is served today

`WireframeServer<F, T, S, Ser, Ctx, E, Codec>` (`src/server/mod.rs`) owns the
accept loop. `F: AppFactory<Ser, Ctx, E, Codec>` builds one `WireframeApp`,
which is prepared once into a shared `PreparedApp`. For each accepted socket,
`spawn_connection_task` (`src/server/connection_spawner.rs`) reads the optional
preamble and calls
`PreparedApp::handle_connection_with_shutdown(stream, stop, origin)`.

That reaches `process_connection` (`src/app/inbound_handler/mod.rs`), which
publishes the connection (allocating its `ConnectionId`), awaits the optional
setup hook, arms a `ConnectionFinalizer<C>` with the setup value, and calls
`ConnectionRuntime::run` (`src/app/connection_runtime/mod.rs`). `run` lends the
setup value to handlers through a `ConnectionView`, drives the frame loop
`process_stream` inside `catch_unwind`, then runs teardown at most once.

The frame loop is where the envelope is compulsory. Its bounds require
`S: FrameMetadata<Frame = Envelope>` and
`Envelope: DecodeWith<S> + EncodeWith<S>`; routes are a
`HashMap<u32, HandlerService<E>>`; replies are stamped with
`set_correlation_id(Option<u64>)`. `FrameCodec` (`src/codec/mod.rs`) has one
`Frame` type for both directions and builds outbound frames from payload bytes
alone, so a reply cannot carry header fields that differ from the request's.

Terms used below: a *frame* is one complete unit as delimited on the wire. A
*request* is the application-level operation an adapter extracts from a frame.
A *completion* is the value the application returns. A *reply context* is the
adapter's private record of how to address the reply. An *operation ticket* is
the framework's local name for one dispatched request. *Settling* a context
means consuming it exactly once, by completion or abandonment.

### What already exists that this work reuses

- `ConnectionView<'conn>` (`src/app/connection_view.rs`): `connection_id()`,
  `peer_addr()`, `preamble::<P>()`, `state::<T>()`.
- `ConnectionFinalizer<C>` and the setup-lending helpers
  (`src/app/connection_runtime/finalizer.rs`, `src/app/lifecycle.rs`).
- `publish_connection`, `await_setup`, `report_outcome`
  (`src/app/inbound_handler/actor.rs`, `process_support.rs`), and the
  preemption helper `run_until_preempted_with`
  (`src/app/inbound_handler/core.rs`).
- Typed preamble support on the server (`src/server/preamble_strategy.rs`),
  used for the Hotline handshake.
- `wireframe_testing::spawn_wireframe_server` and `RunningWireframeServer`
  (`wireframe_testing/src/server_harness/`), and the abort-and-join guard
  `ServerTaskGuard` (`src/test_helpers/server_task/mod.rs`).

### Protocol facts the toys implement

Modbus TCP, from the *Modbus Messaging on TCP/IP Implementation Guide V1.0b*:
every message starts with a seven-byte header of transaction identifier (two
bytes), protocol identifier (two bytes, zero), length (two bytes, the count of
following bytes including the unit identifier) and unit identifier (one byte).
The server copies the transaction, protocol and unit identifiers into the
response. An exception response sets the high bit of the function code and
carries one exception-code byte. A whole message is at most 260 bytes.

Hotline, from `leynos/hotline-protocol-docs` at commit `44ee0e5`
(`docs/protocol/protocol.md` sections 1 to 4, and
`session-transport-contracts.md`): the handshake is twelve bytes,
`TRTP HOTL 00 01 00 02`, answered by eight bytes, `TRTP` and a zero status.
Each transaction then has a 20-byte header: flags (one byte), reply marker (one
byte), type (two), identifier (four), error code (four), total size (four),
data size (four). A direct reply copies the request identifier, sets the reply
marker to one, uses type zero, and carries a status. An empty parameter list is
the two bytes `00 00`, so an empty reply is 22 bytes. Server notifications take
identifiers from a per-connection counter that starts at one. Request
identifiers `0` and `0xFFFFFFFF` are accepted and echoed. A well-formed reply
frame from the client that matches nothing is consumed silently. An unknown
request type receives status one with error text in field 100.

### Tooling

Gates are Makefile targets: `make check-fmt`, `make lint` (rustdoc, Clippy,
Whitaker, YAML and workflow lint), `make test` (workspace tests, all targets
and features), `make test-bdd`, `make test-doc`, `make test-ui` (trybuild),
`make test-wireframe-testing`, `make markdownlint` (which runs `make spelling`),
`make nixie`, `make test-verification` (Stateright). `make fmt` applies Rust
and Markdown formatting. Kani 0.68.0 is pinned in `tools/kani/VERSION`
(upgraded from 0.67.0 during `EP-M3`; see Surprises) and installed on the
development host; Verus `0.2026.05.24.ecee80a` is pinned in `tools/verus/` and
is not installed (`make install-verus`). `make run-verus` runs the proofs
listed in `VERUS_PROOF_FILES` (by default `verus/native_settlement.rs`). Both
prover families are installed and run through `leynos/rust-prover-tools`,
pinned by commit in `tools/rust-prover-tools/REF` and invoked as `prover-tools`
through `uv tool run`; Verus installs into the ignored `.verus/` directory.
Behaviour tests use `rstest-bdd` 0.6.0: a feature
`tests/features/<stem>.feature` with `tests/scenarios/<stem>_scenarios.rs`,
`tests/steps/<stem>_steps.rs` and `tests/fixtures/<stem>.rs`, each declared in
its directory's `mod.rs`.

### Budget survey

Files near the 400-line cap that this work touches:
`src/app/prepared_app/mod.rs` (398), `src/server/mod.rs` (396),
`src/app/connection_runtime/mod.rs` (393), `src/app/inbound_handler/core.rs`
(390), `src/server/connection_spawner.rs` (368). Any addition to these needs an
extraction in the same commit.

Comparable plans: `17-3-3-extract-protocol-agnostic-server-lifecycle-harness`
budgeted 1,500 code lines and finished at 2,438 over 34 files;
`17-3-4-caller-supplied-asynchronous-connector` budgeted 1,000 and reached
1,848; `10-2-2-record-benchmark-acceptance-thresholds` budgeted 800 and reached
1,879. Each overrun was missed scope (typed errors, negative controls, rustdoc,
lifecycle fixtures), ratified by the owner afterwards. No earlier plan covers
phase 21 or RFC 0003.

### Signposts

Documents: `docs/rfcs/rfc-0003-native-message-adapter-boundary.md` (the
contract), `rfc-0004` (the later duplex driver), `rfc-0006` (later framing),
`rfc-0007` (later budgets), `rfc-0008` (later harness);
`docs/developers-guide.md` (naming invariants, tested examples, integration
test layout, formal tooling); `docs/users-guide.md`;
`docs/hardening-wireframe-a-guide-to-production-resilience.md` (shutdown, typed
errors, bounded setup);
`docs/generic-message-fragmentation-and-re-assembly-design.md` and
`docs/multi-packet-and-streaming-responses-design.md` (envelope-path features
the native path deliberately lacks in this item);
`docs/rstest-bdd-users-guide.md`; `docs/rust-testing-with-rstest-fixtures.md`;
`docs/rust-doctest-dry-guide.md`;
`docs/the-road-to-wireframe-1-0-feature-set-philosophy-and-capability-maturity.md`;
`docs/formal-verification-methods-in-wireframe.md`;
`docs/documentation-style-guide.md`.

Prover references: the users' guide of `leynos/rust-prover-tools` (every
`prover-tools` command and option), and in `leynos/chutoro` the files
`verus/session_refresh.rs` (a model proof with its trust statement),
`verus/edge_harvest_proofs.rs` (a root file with sub-modules), the `verus`
target and `VERUS_PROOF_FILES` in its `Makefile`, and the `verus-proofs` job in
`.github/workflows/ci.yml`.

Skills to load when implementing: `rust-router` first, then
`rust-types-and-apis` (trait shape), `rust-state-machines` (ledger and driver),
`rust-async-and-concurrency` (cancellation), `rust-errors`, `rust-unit-testing`,
`proptest`, `kani`, `verus`, `nextest`, `arch-decision-records`,
`en-gb-oxendict`, `commit-message`, and `codegraph-mcp` for navigation.

## Conformance basis

Upstream artefacts, each inspected at `3965f0f8`:

- `docs/roadmap.md` section 21.1, item 21.1.1.
- `docs/rfcs/rfc-0003-native-message-adapter-boundary.md`, status proposed.
- `docs/terms-of-reference.md`, "Draft v0.1, 23 December 2026": goal G1
  (preserve the peer's envelope, fields and reply identity), goal G3
  (predictable cost under explicit limits), success criterion S1, hard
  constraints C1 and C2.
- ADR 0004, 0005, 0012, 0014, 0027, 0028 and 0031 (accepted).
- No technical design document exists for the native boundary. ADR 034,
  written in `EP-M3`, becomes it.

Requirements:

- `REQ-native-types`: independent inbound frame, outbound frame, request,
  completion and reply-context types, with no envelope, serializer, numeric
  route or integer correlation in any bound.
- `REQ-same-api`: both toys use the same public traits and builder.
- `REQ-runnable`: each toy starts from a shell command and answers a peer over
  a real socket.
- `REQ-settle-once`: every dispatched reply context is consumed exactly once,
  on every exit path that resumes inside the connection task.
- `REQ-ticket-local`: tickets are local, never reused, never wire values.
- `REQ-reply-differs`: a reply may differ from its request in type or
  function code, with status set by the handler.
- `REQ-independent-ids`: equal-valued identifiers from the peer and from the
  server coexist unmodified.
- `REQ-boundary-tokens`: zero and maximum identifiers are present tokens.
- `REQ-silent-consume`: a frame the adapter consumes without output completes
  normally with no warning-level log.
- `REQ-handler-context`: the fields a handler can see are enumerated and
  asserted end to end.
- `REQ-bounded`: per-frame action count, pending operations, and inbound and
  outbound frame bytes are capped by the driver.
- `REQ-typed-errors`: malformed input, adapter failure, contract violation,
  resource exhaustion and transport failure are distinct error classes.

Gaps at the base revision:

- `GAP-envelope-runtime`: the only serving path requires `Envelope`.
- `GAP-server-generics`: the server can host only a `WireframeApp`.
- `GAP-single-frame-type`: `FrameCodec` cannot express differing directions.

Trace:

```plaintext
G1/C1 -> REQ-native-types      -> ADR-034 contract -> EP-M3 -> tests/ui/native_adapter_needs_no_serializer.rs
G1/S1 -> REQ-same-api          -> NativeApp         -> EP-M5, EP-M6 -> tests/features/native_adapter.feature
roadmap -> REQ-runnable        -> wireframe-toys    -> EP-M5, EP-M6 -> crates/wireframe-toys/tests/*_binary.rs
RFC0003 -> REQ-settle-once     -> Pending + ledger  -> EP-M3, EP-M4, EP-M7 -> INV-driver-once, L-trace-once
roadmap -> REQ-ticket-local    -> OperationTicket   -> EP-M3 -> tests/ui/operation_ticket_is_not_an_integer.rs
RFC0003 -> REQ-reply-differs   -> Completion        -> EP-M5, EP-M6 -> FX-MB-03, FX-HL-02
RFC0003 -> REQ-independent-ids -> adapter state     -> EP-M6 -> FX-HL-03
RFC0003 -> REQ-boundary-tokens -> ReplyContext      -> EP-M5, EP-M6 -> FX-MB-05, FX-HL-04
RFC0003 -> REQ-silent-consume  -> zero actions      -> EP-M6 -> FX-HL-05
RFC0003 -> REQ-handler-context -> NativeRequestContext -> EP-M5 -> FX-MB-06
G3/C2  -> REQ-bounded          -> FrameLimits       -> EP-M4 -> tests::native_driver::limits
RFC0003 -> REQ-typed-errors    -> NativeSessionError -> EP-M4 -> tests::native_driver::error_classes
GAP-server-generics            -> ServerApplication -> EP-M1, EP-M2 -> existing suite unchanged
```

RFC 0003 requirements deliberately not met here, with their owners: byte and
item charges on metadata and context, and action counts reserved from a shared
budget (21.2.1, 21.8.1); the recovery action and recoverable decode (21.1.2);
ingress ordinals and bounded reordering (21.2.2, 21.8.4); matching scoped by
request direction and bounded retired-identifier history (21.8.7; the toys keep
no such history); encoding into reserved storage (21.8.4; here the driver caps
each encoded frame); PostgreSQL, Domain Name System and Agent Client Protocol
fixtures (21.3.3, 21.7.2, 21.8.7).

## Verification plan

### Abstract model

The settlement ledger tracks which operation tickets are outstanding for one
connection. Model its state as `(cap, next, out, done, open)`: a positive
capacity `cap`; a natural number `next`, the next ordinal to issue; two sets of
naturals, `out` (issued, not settled) and `done` (settled); and a flag `open`.
Initially `next = 0`, both sets are empty and `open` is true.

Operations, each either succeeding with the stated effect or failing and
leaving the state unchanged:

- `issue`: requires `open`, `|out| < cap` and `next < MAX`. Returns `next`,
  adds it to `out`, increments `next`.
- `settle(t)`: requires `t ∈ out`. Moves `t` from `out` to `done`. Fails with
  `NeverIssued` when `t ≥ next`, `AlreadySettled` when `t ∈ done`.
- `close`: sets `open` to false. Always succeeds.

A ticket also carries the generation of the ledger that issued it; `settle` on
a ticket of another generation fails with `ForeignSession`. Generations come
from a process-wide counter that never wraps or reissues a value: it reserves
`0` and `u64::MAX` as sentinels and returns `None` once the space is exhausted,
so two live ledgers never share one. Exhaustion fails the connection closed with
`ResourceExhausted { kind: SessionGenerations }` before the adapter is opened,
and is tested at the boundary with an injectable `GenerationCounter`.

### Invariants and lemmas

- `INV-partition`: `out ∩ done = ∅` and `out ∪ done = {0, …, next − 1}`.
- `INV-bounded`: `|out| ≤ cap`.
- `INV-no-wrap`: `next ≤ MAX`, and `issue` at `next = MAX` fails.
- `L-step`: every operation preserves `INV-partition`, `INV-bounded` and
  `INV-no-wrap`, and a failing operation changes nothing.
- `L-fresh`: a ticket returned by `issue` is in neither `out` nor `done`
  beforehand. (From `INV-partition`: `next` is outside `{0, …, next − 1}`.)
- `L-trace-once`: over any finite sequence of operations from the initial
  state, each ticket has at most one successful `settle`. (By induction on the
  sequence, using `L-step`: success moves `t` into `done`, `done` never
  shrinks, and `settle` requires `t ∈ out`, disjoint from `done`.)
- `L-no-issue-after-close`: after `close`, every `issue` fails.
- `L-drain-total`: if `open` is false and `out = ∅`, then
  `done = {0, …, next − 1}`: every issued ticket was settled exactly once.
- `L-refines`: the production ledger, viewed through the abstraction
  function α (occupied slots to `out`, `next_ordinal` to `next`, phase to
  `open`; `done` is `{0..next} ∖ out`), takes exactly the model's step for
  every operation, including the failure cases.
- `INV-driver-once`: for every reply context the driver accepts, exactly one
  of `complete` or `abandon` is called, on every exit that resumes inside the
  connection task: clean end of stream, decode error, adapter error from
  `classify` or `complete`, encoder or write error, a close action, shutdown,
  and a handler panic.
- `INV-order`: under the serial driver, all output caused by inbound frame
  *N* is written, in action order then sink order, before any output caused by
  frame *N + 1*, and is flushed before a handler is awaited or another frame is
  read.
- `INV-identity`: for every transaction and unit identifier (Modbus) and
  every request identifier (Hotline), the reply carries the identical bytes.

### Axioms (trusted, not verified here)

- `AXIOM-move`: Rust's ownership rules prevent using a non-`Clone`,
  non-`Copy` value after it is moved. `Pending` relies on this.
- `AXIOM-tokio-io`: `AsyncRead`/`AsyncWrite` on `TcpStream` deliver bytes in
  order and report closure as documented by Tokio.
- `AXIOM-unwind`: the build uses unwinding panics. Under `panic = "abort"`
  no cleanup runs; this is an accepted, already documented gap.
- `AXIOM-atomic`: `AtomicU64::try_update` is atomic; a counter whose update
  accepts each value only while it is unused yields distinct previous values to
  concurrent callers and refuses once the sentinels are reached.
- `AXIOM-tools`: Kani 0.68.0 and the pinned Verus are sound for the features
  used. Their internals are not verified here.

### Methods per obligation

Ledger step on production code: `L-step`, `L-fresh`, the three invariants and
`L-refines`.

- Method: Kani inductive-step harnesses.
- Rationale: the ledger is a small pure state machine. An inductive step from
  an arbitrary invariant-satisfying state covers traces of every length for the
  checked capacity, which a five-step trace harness would not.
- Domain: capacity 3; symbolic `next_ordinal` over all `u64`; symbolic runtime
  limit in `1..=3` (so the capacity test is not redundant with the slot
  search); symbolic ledger generation over all `u64`; symbolic slot contents
  constrained to satisfy the invariant; one symbolic operation with a symbolic
  ticket whose generation is drawn independently over all `u64` (so every
  ledger and ticket generation pair is checked, not only the matching value and
  `wrapping_add(1)`).
- Artefact: `src/adapter/ledger/kani.rs` under `#[cfg(kani)]`, with harnesses
  `verify_issue_preserves_invariant`, `verify_settle_preserves_invariant`,
  `verify_close_preserves_invariant` and `verify_failed_operation_is_identity`.
- Evidence: `make check-kani-version`, then
  `cargo kani --harness <name> --exact` for each, reporting
  `VERIFICATION:- SUCCESSFUL` with every `kani::cover!` reported `SATISFIED`.
- Refinement postconditions: a successful `issue` must return the ticket
  `(before_next, before.generation)`, increment `next_ordinal` by one, leave
  the open flag unchanged, raise the occupied count by one, hold the new
  ordinal, and preserve every earlier ordinal (`assert_issue_matches_model`). A
  successful `settle` must remove the named ordinal, lower the occupied count
  by one, preserve every other ordinal, and leave `next_ordinal` and the open
  flag unchanged (`assert_settle_matches_model`). Every success and failure
  must also match the outcome and error class the model predicts:
  `expected_issue_error` returns `Closed`, `Saturated` or `Exhausted` in the
  production precedence, `SettleProbe::expected` returns `ForeignSession`,
  `NeverIssued` or `AlreadySettled` in the production precedence, and
  `assert_refused` compares the actual result with that prediction. The
  failed-operation harness draws the ticket generation independently too, and
  requires a successful settle there to match the model's success prediction.
  The snapshot used for identity and transition checks includes the runtime
  limit (the model's `cap`) and the ledger generation, so a mutation changing
  either is detected; the issue and settle postconditions assert both are
  preserved. The close harness snapshots the complete state before `close`,
  requires `after_close == Snapshot { open: false, ..before }`, asserts the
  closed issue error class, and requires settling the first occupied local
  ticket to succeed with the model's settle postcondition. Each Kani run
  reports six unreachable checks: five `ptr_offset_from::<()>` assertions and
  one `fmt::Arguments::from_str` shift-left assertion in standard-library code
  reached only on an assertion's formatting path.
- Non-vacuity: `kani::cover!` for `Saturated`, `Exhausted`, `AlreadySettled`,
  `NeverIssued`, `ForeignSession`, `Closed`, a successful issue into the last
  free slot, and a drained-empty ledger. Each committed mutation below was
  applied to production `src/adapter/ledger/mod.rs` on 2026-12-24, run against
  the named harness, observed to report `VERIFICATION:- FAILED`, and reverted:

  | Mutation                                | Harness                             | Failing check                               |
  | --------------------------------------- | ----------------------------------- | ------------------------------------------- |
  | settle leaves the slot occupied         | `verify_settle_preserves_invariant` | `!holds_ordinal(&after.slots, ordinal)`     |
  | issue ignores the closed flag           | `verify_issue_preserves_invariant`  | `before_open`                               |
  | `wrapping_add` replaces `checked_add`   | `verify_issue_preserves_invariant`  | `ordinal < ledger.next_ordinal`             |
  | `>` replaces `>=` in the capacity test  | `verify_issue_preserves_invariant`  | `ledger.occupied_count() <= ledger.limit()` |
  | generation check removed from `settle`  | `verify_settle_preserves_invariant` | `probe.generation == before.generation`     |
  | `close` clears the first slot           | `verify_close_preserves_invariant`  | `after_close == expected_close`             |
  | issue checks capacity before closed     | `verify_issue_preserves_invariant`  | `Some(error) == expected`                   |
  | settle checks ordinal before generation | `verify_settle_preserves_invariant` | `Some(error) == expected`                   |
  | `close` raises the runtime limit        | `verify_close_preserves_invariant`  | `after_close == expected_close`             |
  | settle bumps the ledger generation      | `verify_settle_preserves_invariant` | `after.generation == before.generation`     |
  | settle accepts `generation + 1`         | `verify_settle_preserves_invariant` | `Some(error) == expected`                   |

  Three of these mutations initially survived: the capacity mutation was masked
  by the slot search while the runtime limit was fixed at the compile-time
  capacity, and the generation mutation returned `NeverIssued` instead of
  `ForeignSession` without any postcondition checking the error class. The
  symbolic runtime limit, the error-class postconditions and the pre-close
  snapshot were added to close those gaps; the limit and generation snapshot
  fields were added after the follow-up assessment noted those fields were not
  compared; the ledger generation was made symbolically over all `u64` and the
  ticket generation was then drawn independently over all `u64` after the proof
  and completeness assessments noted that only the matching value and
  `wrapping_add(1)` were tested; the other mutations failed on the first
  attempt.

Ledger over long traces and varying capacities: the same properties.

- Method: `proptest` state-machine test against a reference model.
- Rationale: complements Kani's fixed capacity with sampled capacities and
  long traces.
- Domain: capacity 1 to 64; up to 200 operations, including settling stale,
  future and foreign tickets.
- Artefact: `src/adapter/ledger/properties.rs`. The oracle is a
  `BTreeSet`-based model written from the abstract model above, sharing no code
  with the ledger.
- Evidence: `cargo test --lib adapter::ledger::properties` fails before the
  ledger exists (unresolved import) and passes after.
- Non-vacuity: classification counters require each error class and at least
  one full drain across the run. The runner uses a fixed seed
  (`RngSeed::Fixed(0x5eed_1ed6)`) and `TestRunner::new` with no source file
  recorded, so proptest's default `SourceParallel` persistence resolves to no
  file and no ledger regression seed was written; the existing
  `proptest-regressions/` files belong to the pre-existing envelope and client
  properties. A failure is reproduced from the seed printed in the failing
  assertion.

Driver settlement: `INV-driver-once`.

- Method: fault-script property test of the real driver over an in-memory
  duplex stream.
- Rationale: exactly-once for contexts is carried by ownership in the driver,
  not by the ledger. Only running the driver through every failure path can
  show it.
- Domain: a test-only adapter whose reply contexts carry a witness identifier
  and increment shared counters in `complete`, `abandon` and `Drop`. Generated
  scripts choose, per frame, the action list (including several dispatches and
  a close at position *i*) and inject one fault: handler panic, `classify`
  error, `complete` error, encoder error, write failure after *k* bytes,
  shutdown at step *j*, or end of stream.
- Artefact: `tests/native_driver/settlement_faults/`.
- Evidence: `cargo test --test native_driver settlement_faults`. The oracle is
  the counters: for every witness, `complete + abandon == 1` and `drop == 1`.
- Non-vacuity: classification requires every fault kind and at least one
  multi-dispatch frame. Seeded faults applied on 2026-12-24 and observed to
  fail: skipping `abandon` entirely in `release_pending` fails
  `settlement_faults::property::generated_fault_scripts_settle_every_witness_once`;
  continuing past a close action instead of stopping fails
  `settlement_faults::early_close_abandons_remaining_accepted_contexts_as_closed`;
  and reversing the action loop in `Session::run_actions` fails
  `ordering::actions_within_one_frame_run_in_emission_order`.

Unbounded trace theorem: `L-trace-once`, `L-no-issue-after-close` and
`L-drain-total`, for every capacity and every trace length.

- Method: Verus proof on the abstract model.
- Rationale: these are unbounded claims about contractual logic that RFC 0003
  acceptance names ("each dispatch context settles exactly once"). Kani
  establishes the step for one capacity; the trace theorem and the
  all-capacities claim need induction.
- Domain: all `cap > 0`; all finite operation sequences.
- Artefact: `verus/native_settlement.rs` as the root proof entry point (D12),
  with its model, lemmas and negative control split under
  `verus/native_settlement/` to honour the 400-line file limit.
- Evidence: `make run-verus`
  reporting every function verified with zero errors;
  `prover-tools audit trust verus/native_settlement.rs --prover verus`
  reporting nothing the verifier was told to accept; and
  `rg -n "assume|admit|external_body" verus` finding nothing.
- Non-vacuity: a witness lemma exhibits a concrete trace (issue, issue, settle
  0, close, settle 1) satisfying every precondition. The separate weak-guard
  control in `verus/native_settlement/negative.rs` proves a counterexample
  settles one ticket twice. A second negative-control run on 2026-12-24 in
  `verus/native_settlement/model.rs` removed the `done` and `out` membership
  checks from the settle branch of `step`, leaving an unconditional success for
  any `ticket < next` (the same shape as `step_with_weak_guard`), and ran
  `make verus`: the proof failed at `lemma_done_member_blocks_settle`
  (`lemmas_trace.rs:77:9`, postcondition `!step_succeeds(...)`) with
  `23 verified, 1 errors`; the source was restored afterwards. Removing the
  `out` check alone would not reproduce this, because `step` already rejects a
  settled ticket through its `done` check before reaching `out`.
- Residual gap, stated plainly: this is a model proof. Its link to production
  is `L-refines`, checked by Kani for capacity 3 and sampled by `proptest` for
  other capacities. It is not a proof of the Rust source.

Ordering, flush and cleanup: `INV-order`.

- Method: real-socket tests.
- Artefact: `tests/native_driver/ordering.rs`, plus the toy fixtures.
- Evidence: a peer pipelines two requests in one write and reads the replies in
  request order; one frame's control action and dispatch reply arrive in
  emission order; a control frame followed by a dispatch arrives before the
  handler is released (the handler blocks on a test-held gate); teardown
  observes the transport already closed.
- Non-vacuity: reversing the action iteration order fails
  `ordering::actions_within_one_frame_run_in_emission_order` (observed
  2026-12-24).

Identifier preservation: `INV-identity`.

- Method: `proptest` over the full identifier ranges, with the boundary values
  also as named `rstest` cases.
- Artefact: `crates/wireframe-toys/tests/identity_properties.rs`.
- Evidence: the request bytes are built by the test from the specification
  layout, not by the toy encoder; the reply's identifier bytes must equal them.
- Non-vacuity: the planned seeded fault of replying with the ticket ordinal is
  not expressible to an adapter, because `OperationTicket` exposes no numeric
  accessor by design (the compile-fail fixture pins that). Replacing the echoed
  transaction identifier with a fixed value in `ModbusAdapter::complete` failed
  both boundary `rstest` cases and the `proptest` (observed 2026-12-24).

Type-level requirements: `REQ-native-types`, `REQ-ticket-local`, and the
three-parameter server.

- Method: `trybuild` fixtures under `tests/ui/`.
- Artefacts: `native_adapter_needs_no_serializer.rs` (passes: the adapter's
  types implement no bincode trait); `operation_ticket_is_not_an_integer.rs`
  (rejects integer conversion and cloning an `Operation<()>`);
  `server_hosts_native_app.rs` (passes). Plus, per D16, compile-fail fixtures
  for every new public `#[non_exhaustive]` type
  (`native_adapter_close_mode_is_non_exhaustive.rs`,
  `native_adapter_disposition_is_non_exhaustive.rs`,
  `native_adapter_abandon_cause_is_non_exhaustive.rs`,
  `native_adapter_action_is_non_exhaustive.rs`,
  `native_adapter_resource_kind_is_non_exhaustive.rs`,
  `native_adapter_contract_error_is_non_exhaustive.rs`,
  `native_adapter_session_error_is_non_exhaustive.rs`,
  `native_adapter_config_error_is_non_exhaustive.rs`,
  `native_adapter_decoded_is_non_exhaustive.rs`,
  `native_request_context_is_non_exhaustive.rs`,
  `hotline_frame_error_is_non_exhaustive.rs`,
  `modbus_frame_error_is_non_exhaustive.rs`) and for the public `#[must_use]`
  additions on the adapter and toy surfaces (`native_limits_is_must_use.rs`,
  `native_app_builder_is_must_use.rs`, `operation_accessors_are_must_use.rs`,
  `modbus_toys_are_must_use.rs`, `hotline_toys_are_must_use.rs`, and the
  feature-gated `native_app_generation_source_is_must_use.rs`). The limits
  fixture covers framing and frame limits. The generation fixture also covers
  drain requests. `connection_service_is_sealed.rs` and
  `server_application_is_sealed.rs` require the private supertrait diagnostic.
- Evidence: `make test-ui`.

### Formal verification decision

Kani and a model-based property test are warranted for the ledger: it is a
small, pure, contractual state machine. Verus is warranted for exactly one
thing, the unbounded trace theorem, and only with the stated abstraction
relation. Verus is not used for the driver (asynchronous, effectful), the
codecs (finite layouts, covered by fixtures and properties), diagnostics or
hosting plumbing. Stateright suits interleavings and is left to roadmap 21.2.2,
when operations become concurrent. Loom is not needed: the only shared state
added is one atomic counter. Recorded as D9. The panel's dissent on Verus was
put to the owner as OD2, who decided the proof stays.

How the proof shaped the design: the model's `settle` precondition (`t ∈ out`)
forced ticket issue to happen when an action is accepted, not when it is
dispatched (otherwise contexts exist outside `out`); the need for a tractable
Kani state forced a fixed-capacity slot array allocated once per connection;
and the gap between "ledger says settled" and "context was consumed" produced
the single `Pending` record and the driver fault test.

### Suggested BDD features

Proposed feature file `tests/features/native_adapter.feature`, run by
`make test-bdd`. Each scenario drives a toy over a real loopback socket.

```gherkin
Feature: Native protocol adapters
  Two unrelated protocols are served through one adapter API without an envelope.

  Scenario: A Modbus read reply copies the transaction and unit identifiers
    Given a running Modbus TCP toy server
    When a peer sends the read-holding-registers fixture with transaction 0x1234 and unit 0x11
    Then the reply bytes equal the fixture reply
    And the reply carries transaction 0x1234 and unit 0x11

  Scenario: A Modbus handler sets an exception status that differs from the request
    Given a running Modbus TCP toy server
    When a peer sends a request for unsupported function 0x2B
    Then the reply function code is 0xAB
    And the reply exception code is 0x01

  Scenario Outline: Boundary transaction identifiers are present tokens
    Given a running Modbus TCP toy server
    When a peer sends a read request with transaction <transaction>
    Then the reply carries transaction <transaction>

    Examples:
      | transaction |
      | 0x0000      |
      | 0xFFFF      |

  Scenario: A Hotline reply and a server notification share a numeric identifier
    Given a running Hotline toy server with a completed handshake
    When a peer sends a login transaction with identifier 1
    Then a direct reply arrives with identifier 1, reply marker 1 and type 0
    And a notification arrives with identifier 1 and reply marker 0

  Scenario: An unmatched Hotline reply is consumed without output or warning
    Given a running Hotline toy server with a completed handshake
    When a peer sends a reply frame that matches no request
    And the peer then sends a login transaction with identifier 7
    Then the only frames received answer identifier 7
    And no warning was logged

  Scenario: A malformed Modbus header closes the connection without a reply
    Given a running Modbus TCP toy server
    When a peer sends a header whose protocol identifier is 1
    Then the connection closes with no reply bytes

  Scenario: A handler sees the documented connection and request fields
    Given a running Modbus TCP toy server
    When a peer sends a read request for unit 0x11
    Then the handler observed the peer address, a connection identifier, the setup value and unit 0x11
    And the handler did not observe the transaction identifier
```

## Plan of work

### `EP-M0` feasibility probe (prototype, deleted afterwards)

Resolve six uncertainties on a scratch branch that is never pushed. Record each
transcript in `Artefacts and notes`, then delete the branch.

1. Server collapse: change `AppFactory` to carry `type App`, drop the four
   parameters from `WireframeServer`, and run `make typecheck`. Count changed
   files. Go if closures still infer and at most 30 Rust files change.
2. Lifecycle cut: make `process_connection`'s skeleton generic over a
   processing-future constructor and confirm
   `publish_connection::<A::Outbound>` compiles for a non-envelope frame.
3. Handler future: confirm a `NativeHandler` future that borrows
   `ConnectionView<'_>` is `Send`.
4. Toys crate: add an empty `crates/wireframe-toys` depending on the root,
   add it as a root development dependency, and run `make test-feature-gate`
   and the `lading` package check (`make package-crates`).
5. Kani: write a throwaway three-slot ledger and one inductive-step harness;
   measure time and memory under `systemd-run --user --scope -p MemoryMax=8G`.
6. Verus: `make install-verus`, then run a ten-line proof with
   `make run-verus VERUS_PROOF_FILES=<scratch>`. Record whether the pinned
   release runs on its bundled Z3 solver or needs `prover-tools z3 install` and
   `VERUS_Z3_PATH`; whether it accepts `--no-cheating`; and the output of
   `prover-tools audit trust <scratch> --prover verus` on a file with and
   without an `assume`, so the audit is known to detect one.

A no-go on 1 or 2 sets the plan to `BLOCKED` with the measurements. A no-go on
5 triggers the measured-intractable protocol. A no-go on 6 also sets the plan to
`BLOCKED`: the owner has decided the proof stays (OD2), so it is not dropped
or deferred without their word.

### `EP-M1` connection spawner hosts an erased connection service

Assigned: `GAP-server-generics` (internal half), D2, D3. No public change.

Add a crate-private trait `ConnectionService` in
`src/server/connection_service.rs` with one method that serves a
`RewindStream<TcpStream>` given a `ConnectionStop` and a `ConnectionOrigin` and
returns a boxed future of `io::Result<()>`. Implement it for `PreparedApp`.
Change `ConnectionTask` and `spawn_connection_task`
(`src/server/connection_spawner.rs`) and the accept loop
(`src/server/runtime/accept.rs`) to hold `Arc<dyn ConnectionService>`, which
removes the serializer and envelope bounds from the spawner and its tests.

In the same milestone, extract the protocol-neutral skeleton of
`process_connection` into `src/app/connection_lifecycle.rs` as a function
generic over the setup value and a constructor for the processing future.
`process_connection` becomes a caller of it.

Red: add `src/server/connection_spawner_service_tests.rs` with a stub
`ConnectionService` that records its calls; it fails to compile until the trait
exists. Green: the trait and the spawner change. Refactor: the skeleton
extraction, with the existing suite as the oracle.

### `EP-M2` `WireframeServer` hosts any server application

Assigned: `GAP-server-generics` (public half), D2, OD1.

Add the sealed public trait `ServerApplication` (`src/server/application.rs`)
whose `prepare` yields an `Arc<dyn ConnectionService>`. Implement it for
`WireframeApp<S, C, E, F>`. Change `AppFactory` to the shape below and the
server to `WireframeServer<F, T = (), S = Unbound>`.

```rust
pub trait AppFactory {
    type App: ServerApplication;
    type Error;
    fn build(&self) -> Result<Self::App, Self::Error>;
}
```

Update every caller together: `src/server/**`,
`wireframe_testing/src/server_harness/**`,
`tests/server_protocol_hooks/harness.rs`, examples, and the two trybuild
`.stderr` snapshots (`make bless-ui`, then review the diff by hand).

Red: `tests/ui/server_type_has_three_parameters.rs`, a passing fixture that
names `WireframeServer<F, (), Unbound>`; it fails to compile before the change.
Green: the change. Documentation in this milestone: a section in
`docs/v0-4-0-migration-guide.md`, the server passages of `docs/users-guide.md`,
and a `**Breaking:**` bullet in `CHANGELOG.md`.

### `EP-M3` adapter contract and settlement ledger

Assigned: `REQ-native-types`, `REQ-ticket-local`, `REQ-bounded` (item bounds),
`REQ-typed-errors` (types), the ledger obligations, D1, D4, D6, D7.

Create `src/adapter/` with one concern per file, each under 400 lines: `mod.rs`
(module documentation and re-exports), `framing.rs` (`NativeFraming`,
`NativeDecoder`, `NativeEncoder`, `Decoded`, `FrameLimits`), `contract.rs`
(`NativeAdapter`, `NativeHandler`, `NativeRequestContext`), `action.rs`
(`Action`, `CloseMode`, `ActionSink`, `OutboundSink`, `Disposition`,
`AbandonCause`), `ticket.rs` (`OperationTicket`, generation source),
`ledger/mod.rs` (`SettlementLedger`, `LedgerError`) with `ledger/kani.rs` and
`ledger/properties.rs`, `pending.rs` (`Pending`, `PendingOperations`), and
`error.rs` (`NativeSessionError`, `AdapterContractError`). Signatures are in
`Interfaces and dependencies`.

Write ADR 034 as Proposed in this milestone, so the contract is reviewed with
its record.

Red, in order: the ledger property test (fails: no ledger); `rstest` tables for
sink limits, push-after-close rejection and ticket freshness; the Kani
harnesses; the three trybuild fixtures. Green: the smallest implementation for
each. Refactor: split files that approach the cap.

Add `insta` (OD5) and one snapshot test, `src/adapter/diagnostics_tests.rs`,
rendering the `Display` of every error variant and the `Debug` of
`OperationTicket` and `AbandonCause`. These strings are what operators filter
logs on, so their stability across variants is the requirement being pinned.

If OD3 is accepted, replace the `make kani` placeholder with a recipe that runs
`make check-kani-version` and the four harnesses by exact name.

### `EP-M4` serial native driver, hosted

Assigned: `REQ-settle-once` (driver), `REQ-bounded` (bytes), `REQ-typed-errors`,
`INV-order`, D3, D5.

Add `src/adapter/app.rs` (`NativeApp` builder with `on_connection_setup` and
`on_connection_teardown`, and its limits), `src/adapter/prepared.rs`
(`PreparedNativeApp`, its `ConnectionService` and `ServerApplication`
implementations, and a public `handle_connection_result` for callers that own a
transport), and `src/adapter/driver/` (`mod.rs` the loop, `read.rs` the bounded
read buffer, `write.rs` capped encoding and flushing, `shutdown.rs` the exit
sequence).

The loop, in prose. The lifecycle shell owns a `PendingOperations` table and
the adapter state. The processing future borrows both. It races, against the
connection's shutdown and drain signals, a loop that: reads until the decoder
yields a frame, failing with `ResourceExhausted` if the buffer would exceed the
inbound cap and with `Malformed` on a decoder error or a truncated frame at end
of stream; calls `classify`, which pushes into an `ActionSink` that issues a
ticket for each dispatch as it is accepted and rejects any push after a close;
then takes actions in order. A control output is encoded, checked against the
outbound cap and written. A dispatch flushes, awaits the handler, takes its
`Pending`, marks the ledger, calls `complete`, writes the outputs and honours
the returned `Disposition`. A close stops the loop. Output is flushed before
any handler await and before the next read.

When the processing future ends for any reason (returned, errored, panicked or
interrupted by shutdown), the shell runs the exit sequence: abandon every
remaining `Pending` with the cause that matches the outcome (`Closed`,
`Cancelled` or `ProcessingPanicked`); shut down the write half within the
configured close grace; drop the transport; drop the adapter state; run
teardown; then re-raise a panic. If the panic arose inside an adapter call, the
adapter state is considered torn: no further adapter calls are made, the
remaining contexts are dropped with one `error!` event, and this is documented
as an accepted gap beside the existing ones.

Logging: zero actions from `classify` is at most a `trace!` event. Decode
errors and contract violations are `warn!`. Clean end of stream and
adapter-consumed frames return `Ok(())`.

Red: `tests/native_driver/` (declared as an explicit `[[test]]` in
`Cargo.toml`) with a test-only adapter: `settlement_faults.rs`, `ordering.rs`,
`limits.rs` (inbound and outbound caps, action limit, pending cap),
`error_classes.rs` (one test per `NativeSessionError` class), `shutdown.rs`
(drain completes while a handler is blocked and while the peer has stopped
reading), and `hosting.rs` (a `NativeApp` served through
`spawn_wireframe_server`, asserting `connection_id()` is present). Green: the
driver. Refactor: extract until every function is under the complexity cap.

### `EP-M5` runnable Modbus TCP toy

Assigned: `REQ-same-api`, `REQ-runnable`, `REQ-reply-differs`,
`REQ-boundary-tokens`, `REQ-handler-context`, `INV-identity`, D8, D10, D11.

Create `crates/wireframe-toys` (`publish = false`; added to the workspace
members and to the `lading.toml` exclusions; depends on `wireframe` with
default features off where the feature set allows, which `EP-M0` confirms).
Under `src/modbus/`: `frame.rs` (`MbapHeader`, `ModbusRequestFrame`,
`ModbusResponseFrame` as distinct types, with `TransactionId` and `UnitId`
newtypes), `framing.rs` (decoder rejecting a non-zero protocol identifier and a
length of 0 or above 254 before reserving; encoder), `adapter.rs`, `handler.rs`
(functions `0x03` and `0x06`; exception codes chosen by the handler; a
per-connection register bank created in `on_connection_setup`), and `server.rs`
(builds the `WireframeServer`). `src/bin/modbus_tcp_toy.rs` reads `SERVER_ADDR`
through `mockable::Env` at the composition root.

Handler-visible fields, enumerated for the record: connection identifier, peer
address, the lent register bank, the unit identifier and the protocol data
unit. Not visible: the transaction identifier and protocol identifier, which
stay in the reply context.

Fixtures are hand-authored from the specification, stored as hex text with a
provenance comment under `crates/wireframe-toys/tests/data/modbus/`, and never
produced by the toy's encoder:

- `FX-MB-01` read holding registers and its reply.
- `FX-MB-02` write single register and its echo.
- `FX-MB-03` unsupported function: reply function code has the high bit set,
  exception code 01.
- `FX-MB-04` illegal data address (02) and illegal quantity (03).
- `FX-MB-05` transaction identifiers `0x0000` and `0xFFFF`.
- `FX-MB-06` handler-visible context, asserted through a recording handler,
  with transaction and unit both echoed on the wire.
- `FX-MB-07` malformed header and oversized declared length: connection
  closes, no reply, a warning is logged (the negative control for `FX-HL-05`).
- `FX-MB-08` two requests coalesced in one write and one request split
  across two writes.
- `FX-MB-09` read of the register `FX-MB-02` wrote, returned on the same
  connection: proves the write stored the value rather than only echoing it.
- `FX-MB-10` write to an out-of-range address: exception function `0x86`,
  code `0x02`.

Tests: `rstest` unit tables for the codec; `tests/modbus_fixtures.rs` (real
sockets through `spawn_wireframe_server`, `googletest` matchers and
`pretty_assertions` for byte comparisons), including the `FX-MB-09` write then
read and the `FX-MB-10` out-of-range write, plus `src/modbus/mod.rs` for the
bank's store, neighbour and boundary behaviour; `tests/identity_properties.rs`;
`tests/modbus_binary.rs`, which starts `CARGO_BIN_EXE_modbus-tcp-toy` with
`Command::env_clear` and only `SERVER_ADDR`, connects, and exchanges
`FX-MB-01`. Add the Modbus scenarios of the BDD feature, with the root crate
taking `wireframe-toys` as a development dependency.

Red first: the fixture tests and the feature, failing on the missing crate.

### `EP-M6` runnable Hotline toy

Assigned: `REQ-same-api`, `REQ-runnable`, `REQ-reply-differs`,
`REQ-independent-ids`, `REQ-boundary-tokens`, `REQ-silent-consume`.

Under `crates/wireframe-toys/src/hotline/`: `handshake.rs` (the 12-byte
handshake as a typed preamble with the 8-byte reply), `frame.rs`
(`TransactionHeader` and distinct inbound and outbound transaction types, with
`TransactionId` and `TransactionType` newtypes), `framing.rs` (20-byte header
codec; a transaction whose total size differs from its data size is a typed
"fragmentation unsupported" malformed error, since bounded assembly belongs to
21.2.1), `adapter.rs` (state holds the notification counter; a reply-marked
inbound frame yields zero actions), `handler.rs` (login, type 107; anything
else is status 1 with field 100 text, chosen by the handler), and `server.rs`.
`src/bin/hotline_toy.rs` mirrors the Modbus binary.

Fixtures under `tests/data/hotline/`, from the pinned protocol documents:

- `FX-HL-01` handshake and its reply.
- `FX-HL-02` the worked 41-byte login example; the reply has type 0, reply
  marker 1, the request's identifier and the handler's status.
- `FX-HL-03` login with identifier 1 followed by a notification with
  identifier 1 from the server counter.
- `FX-HL-04` request identifiers `0` and `0xFFFFFFFF` echoed.
- `FX-HL-05` an unmatched reply frame is consumed; no output; both logging
  facades (`log` and `tracing`) captured at warning level and above are empty;
  the next request is served.
- `FX-HL-06` unknown type: status 1 and field 100.
- `FX-HL-07` zero size words and a fragmented transaction: connection closes.

Tests mirror `EP-M5`: unit tables, `tests/hotline_fixtures.rs`, the identifier
property, `tests/hotline_binary.rs`, and the Hotline scenarios. A final test,
`tests/same_api.rs`, is generic over `A: NativeAdapter` and starts both toys
through one function, which is the evidence for `REQ-same-api`.

### `EP-M7` unbounded settlement proof

Assigned: `L-trace-once`, `L-no-issue-after-close`, `L-drain-total`, OD2.

Write `verus/native_settlement.rs` as the root proof entry point (D12): the
model as `spec` functions, `L-step` per operation, then the trace lemmas by
induction on the operation sequence, the witness lemma and the negative control
described above. Its submodules live under `verus/native_settlement/` so no
proof file exceeds the 400-line limit. Open it with a "What is proved, and what
is trusted" header in the manner of chutoro's `verus/session_refresh.rs`: it
states that the proof is of an independent model, gives the abstraction
function α, and names the Kani harnesses and tests that check it against
production. If OD3 stands, replace the `make verus` placeholder with a recipe
that passes a `VERUS_PROOF_FILES` list to `prover-tools verus run` as repeated
`--proof-file` arguments, and update the developers' guide passage that
describes the placeholder. Record the proof inventory, what it does and does
not establish, and the trigger choices in
`docs/formal-verification-methods-in-wireframe.md` and the developers' guide.

Proof-engineering detail (auxiliary set lemmas, triggers) is left to this
milestone. If a lemma proves unnecessary or needs splitting, update
`Verification plan` first.

### `EP-M8` documentation and delivery closure

- ADR 034: complete it and, on the owner's acceptance, set it to Accepted
  with the date. It records the contract, `Pending` ownership, the `Send` and
  cancellation decision, the hosting change, the interim status of the serial
  driver with the list of shipped capabilities it lacks (read timeout,
  inactivity deadline, push queues, recovery hook, memory budgets, middleware,
  fragmentation and assembly, streaming responses), and the per-toy table of
  handler-visible fields.
- Dated addenda to ADR 0004 and ADR 0005 (the envelope is no longer the only
  path) and ADR 0031 (issue 1014 is partly resolved; native-request fields are
  adapter-chosen).
- RFC 0003: an "Implementation outcome" section; status stays proposed.
- `docs/users-guide.md`: a new section on native adapters with a complete
  Modbus example, each fence carrying a `tested-example` marker.
- `docs/developers-guide.md`: replace the "proposed boundaries" wording for
  RFC 0003; glossary rows for request, completion, reply context and operation
  ticket; the internal interfaces (`ConnectionService`, the lifecycle skeleton,
  the driver); the harness and proof inventory; and the reuse strategy (new
  protocols add a module to `crates/wireframe-toys`; nothing protocol-specific
  enters `src/`).
- `docs/repository-layout.md`, `docs/contents.md`, `CHANGELOG.md`.
- Tick roadmap 21.1.1 with links to the evidence.

Stale-claim search, excluding `docs/execplans/`:
`rg -n "compulsory|must .* Envelope|only .* WireframeApp" docs --glob '!execplans/**'`.

## Milestones and plateaus

Every milestone ends with the gate sequence in `Concrete steps` passing, and
with this conformance check answered in `Outcomes & retrospective`:
requirements assigned are met; the design in ADR 034 is still followed; no
upstream assumption was falsified; no public interface or dependency beyond
`Constraints` was added; no trust boundary or wire format of the existing
envelope path changed; trace links are current.

- `EP-M1`. Outcome: the spawner serves an erased service; behaviour
  unchanged. Evidence: the existing suite passes unmodified; the new stub test
  passes. Recovery: revert the milestone's commits. Remaining: public change.
  Compatibility: none.
- `EP-M2`. Outcome: the server type has three parameters; all callers
  updated. Evidence: `make test`, `make test-ui`,
  `make test-wireframe-testing`. Recovery: revert; `EP-M1` stands alone.
  Remaining: nothing native exists yet. Compatibility: none (pre-1.0; migration
  guide entry only).
- `EP-M3`. Outcome: the contract compiles and the ledger is verified within
  bounds; nothing serves traffic. Evidence: property test, four Kani harnesses
  with satisfied covers, trybuild fixtures. Recovery: the module is additive;
  revert or continue. Remaining: driver. Compatibility: none.
- `EP-M4`. Outcome: a native application is hosted and fault-tested with a
  test adapter. Evidence: `tests/native_driver/*`. Recovery: additive.
  Remaining: real protocols. Compatibility: none.
- `EP-M5`. Outcome: the Modbus toy runs and passes `FX-MB-*`. Evidence:
  fixture tests, binary test, BDD scenarios. Recovery: the crate is additive.
  Remaining: second protocol. Compatibility: none.
- `EP-M6`. Outcome: the Hotline toy runs and passes `FX-HL-*`; both use one
  API. Evidence: as `EP-M5`, plus `same_api.rs`. Remaining: unbounded proof,
  documents. Compatibility: none.
- `EP-M7`. Outcome: the trace theorem is proved. Evidence: `make run-verus`
  and the trust audit. Recovery: no other milestone depends on it, but the
  owner has decided it stays (OD2), so a failure blocks completion.
- `EP-M8`. Outcome: records and guides match the code; roadmap ticked.

## Concrete steps

Run every gate sequentially from the repository root, with output captured and
the exit status preserved:

```plaintext
set -euo pipefail
B=$(git branch --show-current)
make check-fmt            2>&1 | tee /tmp/check-fmt-wireframe-$B.out
make lint                 2>&1 | tee /tmp/lint-wireframe-$B.out
make test                 2>&1 | tee /tmp/test-wireframe-$B.out
make test-ui              2>&1 | tee /tmp/test-ui-wireframe-$B.out
make test-doc             2>&1 | tee /tmp/test-doc-wireframe-$B.out
make test-wireframe-testing 2>&1 | tee /tmp/test-wt-wireframe-$B.out
make markdownlint         2>&1 | tee /tmp/markdownlint-wireframe-$B.out
make nixie                2>&1 | tee /tmp/nixie-wireframe-$B.out
```

Focused commands, red then green:

```plaintext
EP-M1  cargo test --lib server::connection_spawner_service_tests
       Red: error[E0432] unresolved import `ConnectionService`.  Green: passes.
EP-M2  make test-ui
       Red: server_type_has_three_parameters.rs fails to compile.  Green: passes.
EP-M3  cargo test --lib adapter::
       Red: unresolved module `adapter`.  Green: all pass.
       make check-kani-version && cargo kani --harness adapter::ledger::kani::verify_issue_preserves_invariant --exact
       Expected: "VERIFICATION:- SUCCESSFUL", every cover "SATISFIED".
EP-M4  cargo test --test native_driver --all-features
       Red: test target missing.  Green: all pass.
EP-M5  cargo test -p wireframe-toys modbus && make test-bdd
       Red: package `wireframe-toys` not found.  Green: all pass.
       cargo run -p wireframe-toys --bin modbus-tcp-toy   (SERVER_ADDR=127.0.0.1:1502)
EP-M6  cargo test -p wireframe-toys hotline && make test-bdd
EP-M7  make install-verus && make run-verus
       Expected: "verification results:: N verified, 0 errors".
```

Proof and host-only checks (Kani, Verus) are not part of `make test`. They are
run and their transcripts recorded at `EP-M3` and `EP-M7`. Known host effects
are not regressions: compile-slot queueing under shared build admission, and
the saturation-sensitive `fragmented_response_pipeline` behaviour test.

Commit after each change with gates passed; push every commit. Only the commit
that completes a milestone omits the `[skip ci]` trailer.

## Validation and acceptance

The work is done when all of the following can be observed:

- Starting `modbus-tcp-toy` and sending `FX-MB-01` with any raw TCP client
  returns the fixture reply byte for byte; likewise `hotline-toy` and
  `FX-HL-01` to `FX-HL-03`.
- `make test` passes, with every `FX-MB-*` and `FX-HL-*` test, the fault
  script property, and `same_api.rs` failing before their milestone and passing
  after.
- `make test-bdd` passes all scenarios of `native_adapter.feature`.
- `make test-ui` passes, including the compile-fail ticket fixture.
- The four Kani harnesses succeed with all covers satisfied, and each
  committed mutation makes its harness fail.
- `make run-verus` verifies with
  zero errors, and the trust audit finds no trusted annotations.
- `make check-fmt`, `make lint`, `make markdownlint` and `make nixie` pass.
- `rg -n "Envelope|bincode|Serializer" src/adapter` finds nothing outside
  comments, and `rg -ni "hotline|modbus" src --glob '!**/tests/**'` finds no
  new production match.

Performance: no threshold is set; the driver boxes one future per connection,
as the existing runtime does. Security: the byte caps are the security-relevant
behaviour and are tested in `limits.rs`.

## Idempotence and recovery

Every step is additive or a pure refactor and can be re-run. `EP-M0` works on a
scratch branch that is deleted. A failed milestone is recovered by reverting
its commits; milestones `EP-M3` onwards add files without altering the envelope
path. `make bless-ui` rewrites trybuild snapshots: review its diff before
committing. Seeded faults and mutations are applied, observed and reverted
within one step; confirm with `git status` that none remains. No data
migration, persistent format or deployed peer is involved.

## Artefacts and notes

Reconnaissance observations (not implementation results), at `3965f0f8`:

```plaintext
Occurrences of "Ser, Ctx, E, Codec": 110 lines in 17 files (12 Rust, 2 .stderr, 3 docs).
make kani / make verus: print "FORMAL-SKIP: ... not yet implemented" and exit 0.
cargo kani --version: cargo-kani 0.67.0.   verus: not on PATH.
```

EP-M0 probe transcripts (2026-12-24, scratch branch deleted):

```plaintext
server collapse: library and all workspace targets compiled with
  WireframeServer<F, T = (), S = Unbound> and AppFactory { type App }.
kani verify_issue_preserves_invariant: VERIFICATION SUCCESSFUL, 329 checks,
  1.17 s verification, ~46 s wall, MemoryMax=8G.
kani verify_cover_saturated: 1 cover satisfied.
verus probe: verified with bundled Z3; --extra-arg=--no-cheating accepted;
  repeated --proof-file accepted.
audit trust (clean probe): 0 trusted items.
audit trust (probe with assume): 1 trusted item naming the assume line.
```

The feature-gate and `package-crates` checks for the toys crate are re-run on
the real branch in EP-M5, because the first probe ran while the library was
mid-refactor.

Design review: a three-agent panel covering six lenses returned two "revise"
verdicts and one "proceed with conditions". Decisions D2 to D9 and D11 carry
its findings; the points not adopted are recorded in D6 and OD2.

## Interfaces and dependencies

Target signatures at the end of `EP-M4`. Names are prescriptive; bodies and
private helpers are not.

```rust
// wireframe::adapter::framing
pub trait NativeFraming: Send + Sync + 'static {
    type Inbound: Send + 'static;
    type Outbound: Send + 'static;
    type Decoder: NativeDecoder<Frame = Self::Inbound> + Send;
    type Encoder: NativeEncoder<Frame = Self::Outbound> + Send;
    fn decoder(&self) -> Self::Decoder;
    fn encoder(&self) -> Self::Encoder;
    fn limits(&self) -> FrameLimits;
}
pub trait NativeDecoder {
    type Frame;
    type Error: std::error::Error + Send + Sync + 'static;
    fn decode(&mut self, src: &mut bytes::BytesMut) -> Result<Decoded<Self::Frame>, Self::Error>;
}
pub trait NativeEncoder {
    type Frame;
    type Error: std::error::Error + Send + Sync + 'static;
    fn encode(&mut self, frame: Self::Frame, dst: &mut bytes::BytesMut) -> Result<(), Self::Error>;
}
#[non_exhaustive]
pub enum Decoded<F> { Frame(F), NeedMoreBytes }

// wireframe::adapter::contract
pub trait NativeAdapter: Send + Sync + 'static {
    type Inbound: Send + 'static;
    type Outbound: Send + 'static;
    type Request: Send + 'static;
    type Completion: Send + 'static;
    type ReplyContext: Send + 'static;
    type State: Send + 'static;
    type Error: std::error::Error + Send + Sync + 'static;

    fn open(&self, connection: &ConnectionView<'_>) -> Self::State;
    fn classify(
        &self,
        state: &mut Self::State,
        frame: Self::Inbound,
        actions: &mut ActionSink<'_, Self>,
    ) -> Result<(), Self::Error>;
    fn complete(
        &self,
        state: &mut Self::State,
        operation: Operation<Self::ReplyContext>,
        completion: Self::Completion,
        out: &mut OutboundSink<'_, Self::Outbound>,
    ) -> Result<Disposition, Self::Error>;
    fn abandon(&self, state: &mut Self::State, operation: Operation<Self::ReplyContext>, cause: AbandonCause);
}
pub trait NativeHandler<A: NativeAdapter>: Send + Sync + 'static {
    fn handle(&self, request: A::Request, context: NativeRequestContext<'_>)
        -> impl Future<Output = A::Completion> + Send;
}

// wireframe::adapter::action
#[non_exhaustive]
pub enum Action<A: NativeAdapter + ?Sized> {
    Dispatch { request: A::Request, reply_context: A::ReplyContext },
    SendControl(A::Outbound),
    Close(CloseMode),
}
#[non_exhaustive] pub enum CloseMode { Graceful, Immediate }
#[non_exhaustive] pub enum Disposition { Continue, Close(CloseMode) }
#[non_exhaustive] pub enum AbandonCause { Closed, Cancelled, ProcessingPanicked }
```

`Operation<C>` pairs a reply context with its `OperationTicket` for diagnostics
and is not `Clone`. `NativeRequestContext<'_>` is `#[non_exhaustive]` and
exposes `connection() -> &ConnectionView<'_>` and `ticket() -> OperationTicket`.
`OperationTicket` is `Copy + Eq + Debug` with no conversion to or from an
integer. `FrameLimits` holds non-zero inbound and outbound byte caps.
`classify`, `complete` and `abandon` are synchronous and must be bounded; this
is documented on the trait.

Hosting, at the end of `EP-M4`:

```rust
let app = NativeApp::new(adapter, framing, handler)
    .on_connection_setup(|| async { RegisterBank::default() })?;
let server = WireframeServer::new(move || app.clone()).bind(address)?;
```

Reuse policy: `wireframe::adapter` owns the contract and the driver;
`src/app/connection_lifecycle.rs` owns the lifecycle skeleton for both paths;
`crates/wireframe-toys` owns every protocol. A second lifecycle, a second
accept loop, or protocol parsing under `src/` would each violate the design.
Dependencies: `insta` (development only, latest 1.x, plain version requirement)
and nothing else.

## Revision note

- 2026-12-23: initial draft. Reconciled against `origin/main` at `3965f0f8`:
  prerequisites 20.1.3 and 17.3.3 to 17.3.5 are shipped; 21.1.2 onwards are out
  of scope; formal targets are placeholders. A design panel review changed the
  lifecycle cut, the hosting sequence, the settle/abandon split, ticket issue
  time, the framing traits, the byte caps and the home of the toy code before
  this draft was written. No implementation has started.
- 2026-12-24: the owner accepted OD1 and OD4 and decided OD2: keep the Verus
  proof, using `leynos/rust-prover-tools` with `leynos/chutoro` as the worked
  example. Added D12. The proof file is now the self-contained
  `verus/native_settlement.rs`; its evidence adds `prover-tools audit trust`;
  `EP-M0` gains Z3, `--no-cheating` and audit checks; a failed Verus probe or
  proof now blocks the plan and no longer defers `EP-M7`. Remaining work is
  otherwise unchanged. No implementation has started.
- 2026-12-24: implementation completed across `EP-M1` to `EP-M8`. Recorded
  the Kani 0.68.0 pin upgrade, the server-collapse inference discovery, the
  Loom gating fix, the closure conformance check, gate transcript and budget
  overrun in Surprises and Outcomes.
- 2026-12-24: hosted CI found a spelling-gate miss (`initialised` in the driver
  and the driver shell) and hosted CodeScene findings on the first push. Fixed
  by decomposing `read_frame`, the Kani `any_state`/`assert_invariants` helpers
  and the ledger property case runner; adding `ParameterSize` and `ReplyStatus`
  newtypes to the Hotline header and `HotlineCompletion`; and deduplicating the
  Hotline codec and fixture tests. The prescribed `NativeAdapter::complete`
  signature keeps its four contract inputs plus `&self`, so each of the seven
  implementations carries a dated `@codescene` directive naming that contract
  as the reason. Recorded, rather than a further Surprise.
- 2026-12-24: addressed the three CodeRabbit pre-merge warnings. Added D13 and
  the native-session termination counter with its `error_class` label, a
  driver-level observability test, and the metrics-disabled and users-guide
  documentation. Updated the developer guide's stale formal-verification
  placeholder paragraph and recorded the Kani 0.68.0 pin reason and the
  `make install-kani` digest workaround. Signposted the native adapter boundary
  in the migration guide under "Adopt what is new".
- 2026-12-24: addressed the CodeRabbit completeness and proof assessments. Added
  D14 and the four repairs: inbound-cap byte accounting across decoder-owned
  state with incremental-decoder and EOF tests; a guarded `abandon` and a
  guarded lifecycle `finish` that preserve teardown and the original panic;
  Kani refinement postconditions with a symbolic runtime limit and recorded
  mutation failures; and a fail-closed, injectable generation counter with
  `ResourceKind::SessionGenerations`. Added the EP-M1
  `connection_spawner_service_tests.rs` stub-service test, the EP-M4
  pending-write drain test, the EP-M6 `hotline_silent_consume.rs` two-facade
  `FX-HL-05` test, and the `ordering.rs` emission-order case used by the
  mutation check. Recorded the seeded-fault and mutation results in the
  Verification plan and updated the guides, RFC outcome and ADR addendum. Plan
  revision blob recorded in the ledger after commit.
- 2026-12-24: addressed the follow-up completeness assessment. `release_pending`
  re-raises an `abandon` panic after reporting torn state, so a cleanup panic
  with clean processing is propagated after teardown (new regression test with
  no earlier processing panic, and both panic tests assert the re-raised
  payload's message); the Kani harnesses now require the model's outcome and
  error class for every success and failure, and the close harness compares the
  state before and after `close` (three further mutations recorded); and the
  EP-M4 drain test uses an instrumented `PendingWrite` transport plus a
  test-support `ConnectionDrain` seam, so the drain is requested only after a
  pending write is deterministically observed. Recorded the executed Verus
  negative-control run (the `done` and `out` membership checks removed from the
  settle branch of `step`, admitting any `ticket < next`:
  `23 verified, 1 errors` at `lemmas_trace.rs:77:9`) and clarified that the
  ledger proptest writes no regression file because its fixed-seed runner has
  no source file. Updated D14, the Verification plan and the guides.
- 2026-12-24: addressed the second follow-up completeness assessment. The
  Kani `Snapshot` now includes the runtime limit and the ledger generation, and
  the issue and settle postconditions require both to be preserved, so a change
  to either is detected; two further mutations (`close` raising the runtime
  limit, settle bumping the generation) were observed to fail. The complete
  close transition compares the full snapshot before and after `close`. Four
  harness runs pass at 828/4, 739/6, 860/1, 758/6 with six unreachable checks
  each (the numbers below were 745/4 and 757/6 before the independent ticket
  generation repair). The completeness reply confirmed the abandonment panic,
  EP-M4 pending write and other earlier findings resolved.
- 2026-12-24: addressed the second follow-up proof assessment. `any_state` now
  draws the ledger generation symbolically over all `u64`, and the settle
  harnesses derive local and foreign ticket generations from it
  (`wrapping_add(1)`), so the generation predicate is exercised for every `u64`
  rather than `1` and `2`; harness runs pass at 828/4, 739/6, 860/1, 758/6 with
  six unreachable checks each. Corrected the `verus/native_settlement.rs`
  header: the negative-control run removes both the `done` and `out` membership
  checks (the shape of `step_with_weak_guard`), and weakening only `out` would
  not reproduce the failure because `done` still refuses a settled ticket.
- 2026-12-24: addressed the third follow-up completeness and proof assessments.
  The settle harness and the failed-operation harness now draw the ticket
  generation independently over all `u64` rather than from the ledger
  generation with `wrapping_add(1)`, so every ledger and ticket generation pair
  is checked; covers assert matching and non-matching generations, and a
  successful settle in the failed-operation harness must match the model's
  success prediction. A mutation accepting a foreign ticket whose generation is
  `generation + 1` was observed to fail `verify_settle_preserves_invariant`
  (`Some(error) == expected` and `probe.expected(&before).is_none()`), making
  eleven recorded mutations. Harness runs pass at 828/4, 739/6, 860/1, 758/6
  with six unreachable checks each. The proof header's Kani scope line now
  names independently symbolic ledger and ticket generations.
- 2026-12-24: addressed the pre-merge reconciliation follow-up on the
  Observability row. Generation exhaustion in `NativeDriver::process` was
  returned directly from `PendingOperations::new` without reaching
  `finish_transport`, so no counter increment or termination warning was
  recorded. The fail-closed path now shares `record_session_termination` with
  `finish_transport` through `generation_exhausted`, counts one
  `resource_exhausted` termination and emits the matching warning before
  returning the error with the adapter still unopened and teardown still run.
  `NativeApp::with_generation_source` (test-support, `doc(hidden)`) injects an
  exhausted source; new test
  `tests/native_driver/termination_observability.rs::generation_exhaustion_is_counted_and_refused_before_open`
  checks the counter, the warning, that `open` was not called and that
  teardown ran; reverting to the unrecorded error made it fail with
  `error_class=resource_exhausted should count 1, got 0`. Updated D13, the
  observability document, users' guide and developers' guide.
- 2026-12-24: renumbered the native protocol adapter ADR from 033 to 034 after
  `main` took ADR 033 for the shared packet payload storage record (11.1.1).
  Updated the file name, title, contents index, and every cross-reference
  (CHANGELOG, roadmap, RFC 0003, developer and plan text) in one atomic commit
  before merging `main`.
- 2026-12-25: merged `main` at `1d714cea` into the branch (`ad771b01`). The
  only conflict was `docs/contents.md`; it was resolved by keeping main's ADR
  033 (shared packet payload storage, 11.1.1) and this branch's ADR 034 (native
  protocol adapter boundary). `CHANGELOG.md`, `docs/developers-guide.md` and
  `docs/roadmap.md` auto-merged with exactly main's additions on top of the
  branch; no weave comment artefacts were introduced. The merged tree passes
  every repository gate (test 4185/0/6, test-bdd 383, test-workflow-contracts
  660, markdownlint 0 issues in 174 files, formal-pr Kani 828/4, 739/6, 860/1,
  758/6 and Verus 24 verified 0 errors). PR body updated to point at ADR 034
  and record the merged-head validation.

- 2026-12-25: addressed the CodeRabbit pre-merge Testing and Observability rows.
  Added D15. `src/adapter/driver/shutdown.rs` now warns on a failed flush or
  shutdown with `stage = "native_shutdown"`, `operation` and bounded
  `error_kind`, raises the close-grace expiry to `warn!` with `grace_ms`, and
  increments the new unlabelled `wireframe_native_close_grace_expiries_total`
  counter (`src/metrics/native_close.rs`). New
  `tests/native_driver/close_observability.rs` drives failing and stalling
  close transports on a paused clock through one `rstest` table over a
  `CloseFault` case enum, including a shutdown that stalls after a successful
  flush; the metrics-disabled feature-gate consumer pins the counter name.
  `CloseFaultIo` and `CloseFault` join the driver test support.
  `crates/wireframe-toys/tests/hotline_handshake_rejection.rs` covers bad
  magic, unsupported version and unsupported sub-version, asserting an
  independent eight-byte `TRTP\x00\x00\x00\x01` literal rather than the
  production constant, no trailing session bytes and a warning naming the
  decoder reason; bypassing `HotlineHandshake::validate` made all three cases
  fail and removing the shutdown warnings and counter made the close tests
  fail. Updated the users' guide, observability document and developers' guide,
  including the note that the interim serial native driver emits no throughput
  or latency metric.

- 2026-12-25: addressed the CodeRabbit pre-merge Testing (Overall) Modbus
  write-path gap and the completeness follow-up notes. Added `FX-MB-09` (write
  `0x1234` to register `0x000A`, then read it on the same connection) and
  `FX-MB-10` (write to out-of-range address `0x0040`, exception `0x86 0x02`) as
  hand-authored hex fixtures; `crates/wireframe-toys/src/modbus/mod.rs`
  unit-tests `RegisterBank::write` and `read` for the stored value, untouched
  neighbours, the last register, the past-the-end boundary and the failed-write
  path. Mutation check: storing to `address + 1` made three bank unit tests and
  the `FX-MB-09` fixture test fail.
  `tests/native_driver/close_observability.rs` now captures warnings into a
  thread-local subscriber buffer instead of a shared `#[traced_test]` scope, so
  each `rstest` case sees only its own warnings, and a stalled or clean close
  must log no shutdown-failure warning; a mutation adding one on grace expiry
  failed both stalled cases.

- 2026-12-26: addressed the CodeRabbit pre-merge Testing (Compile-Time / Ui)
  row and the completeness assessment at `ddb45128`. Added D16: compile-fail
  trybuild fixtures for every new public `#[non_exhaustive]` type and for the
  public `#[must_use]` additions on the adapter and toy surfaces, registered in
  `register_native_adapter_fixtures`; and termination-log safety so
  `record_session_termination` logs only `error_class` while
  `NativeSessionError`'s handwritten `Debug` omits source text (the shared
  `report_outcome` and spawner warnings use `?error`), with a peer sentinel
  test module `peer_log_safety.rs` and a unit test in `diagnostics_tests.rs`.
  `tests/native_driver/support/capture.rs` moves the thread-local warning
  buffer out of `close_observability.rs` for reuse. The adapter vocabulary
  types were split into one single-error fixture each after a full `make test`
  run saw the multi-function fixtures emit their `E0004` errors in
  nondeterministic order.

- 2026-12-27: the owner accepted ADR 034 and approved the revised ceilings
  and single PR. The toy fixtures now discard constructor and accessor results
  directly. The focused run of
  `cargo test --test compile_error -- compile_tests trybuild=toys_are_must_use.rs`
  passed with 48 Hotline and 34 Modbus diagnostics. Two Hotline methods occur
  twice. The earlier merged-tree test run was interrupted during compilation
  and provides no pass evidence.

- 2026-12-28: all 20 local gates passed on commit `3d48359d`, including
  `make test-msrv`. The committed CodeRabbit CLI review completed against
  `fb5c8019` and reported 14 findings. All 14 prompted repairs. Both binaries
  retain signal errors. The Hotline encoder rejects short payloads without
  writing. The unknown-type request now has empty fields and zero status. The
  Modbus split test waits for the decoder to observe the prefix. Ordering tests
  join their tasks, fault scripts honour a close at dispatch zero, and
  witnesses without events fail verification. Log matching works independently
  of metrics. The remaining repairs narrow lint expectations and correct the
  documentation. Revalidation passed on `8020e560` (20 gates plus 39 native
  driver tests). The incremental CLI review returned no findings. Hosted Rust
  1.95 passed. CodeScene flagged an 80-line Hotline UI entry point. Extracting
  the handler and server calls preserved 48 diagnostics and cleared the local
  delta. The revised branch uses 247 files and 15,402 net code lines.

- 2026-12-28: `make test-ui` emitted E0638 before E0639 for the request
  context, reversing their order in the successful workspace run. Separate the
  literal and pattern into independent fixtures so both diagnostics remain
  required without constraining compiler scheduling. The revised total is 249
  files and 15,404 net code lines against `fb5c8019`.

- 2026-12-28: hosted CI passed on `21749aec`. The pre-merge review identified
  missing upper-bound checks and stale lifecycle references. Added inclusive
  and excessive payload cases and recorded the processing borrow in ADRs 012
  and 031. Removing the header size guard made only the oversized case fail with
  `NeedMoreBytes` instead of `PayloadTooLarge(65537)`. Restored the guard
  before validation. FX-HL-05 now sends the byte-identical FX-HL-04
  zero-identifier reply as an unmatched client reply, retaining both tests and
  freeing one file for the ADR 012 addendum. The change spans 250 files.

- 2026-12-28: combined the short and oversized response checks in one
  parameterized table. All 22 local checks passed on `cb4f7903`, including the
  focused Hotline codec run (19 passed). Merged dependency updates through
  `5c50c23b`. The workflow files match main and the lockfile retains the toy
  and snapshot dependencies. Relative to that base the change covers 250 files,
  15,439 net code lines, 59 configuration lines and 947 documentation lines.
  Recheck the combined tree before publication.

- 2026-12-28: all 22 local checks and hosted build, package, minimum Rust,
  CodeQL and CodeScene checks passed on `9ee33d8c`. Added six loopback cases
  for short and long Modbus reads and writes and missing banks, and a Hotline
  counter wrap test. Returning address errors for malformed data, echoing
  requests without a bank and permitting zero after wrap made all seven cases
  fail. Restored production code. Retained the handler-visible fields and error
  choices required by EP-M5, EP-M6 and ADR 034.

- 2026-12-28: `a54bea8b` passed the local and hosted checks. The whole-plan
  and proof assessments cleared the candidate within the recorded proof bounds.
  Formal review requested changes. The ordering test now observes successful
  transport shutdown at teardown entry (four ordering tests passed). The gate
  transcript stops on the first failure. Grouping related fixtures preserved
  all twelve must-use errors and freed space for both sealing diagnostics and
  the unsafe-boundary inventory within the approved 250 files.

- 2026-12-28: worker cancellation now interrupts pending setup on both paths.
  Added bounded metrics and spans for native sessions and dispatch. The pinned
  binary installer still rejects the frontend digest. The existing source
  installation route passed a staged install and version check for Kani 0.68.0
  with CBMC 6.11.0 without replacing the shared tools.

- 2026-12-28: all 22 local checks passed on `bb24b21c`, including 4,275
  workspace tests, 390 behavioural tests and 43 native driver tests. The change
  uses 15,844 net code lines and 250 files against `5c50c23b`. CodeRabbit
  confirmed all ten inline repairs. Its plan assessment identified ambiguous
  wording about simultaneous setup signals. Both guides now record the
  selection order, including drain expiry ahead of worker cancellation.

- 2026-12-28: the refreshed compile-time review called for a regression check
  on operation ownership. The registered ticket fixture now also attempts to
  clone an operation with a cloneable unit context. Its diagnostic must retain
  both the original conversion failure and the missing method error.

- 2026-12-28: the focused ownership diagnostic passed. The parallel driver
  suite captured a resource warning without the debug spans in one case.
  Adopted the delivery-span tests' retained dispatchers and interest rebuild to
  protect debug callsites while other tests register warning subscribers. The
  assertion still requires both nested spans and excludes peer data.

- 2026-12-28: all 25 consecutive parallel runs of the native driver binary
  passed (43 tests each). The focused Cargo invocation also runs metrics-only
  cases because the development graph enables default features through
  `wireframe_testing`. The separate `make test-feature-gate` consumer provides
  the metrics-disabled check. Corrected earlier descriptions of these runs.

- 2026-12-28: the refreshed module documentation check on `fc9741a8` called
  for more context in new Rust modules. The full local history confirms the
  merge base is `5c50c23b`. Expanded all 25 one-line introductions outside the
  compile fixtures, including the 21 cited modules. The proof changes are
  comments only. The branch now uses 15,941 net code lines in 250 files.

- 2026-12-28: all 22 gates, hosted CI and CodeScene passed on `987ed5ad`.
  Unit Architecture identified test recording in the default Modbus path. The
  owner approved changing the unpublished toy API to move observation into test
  support and rename the bank mutation to `set_register`. No protocol-specific
  API enters Wireframe. The shared connection view requires interior
  mutability, so the bank names its locked storage. Generation exhaustion now
  names its recording side effect. The grouped framing and drain fixtures
  retain all seven disputed errors.

- 2026-12-28: merged the alpha2 release preparation at `109b9b67`. Kept
  native changes under Unreleased and identified their post-alpha2 scope in the
  migration guide. The Modbus compile fixture no longer discards a removed
  observer constructor. Its 33 remaining errors include the updated compiler
  suggestion for the stateless handler. Bank tests now live in their parent
  module, freeing a file for the shared test decorator.
