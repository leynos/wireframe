# Compose a running server with a caller-supplied connector (17.3.4)

Status: COMPLETE — implemented, validated, and delivered for review on
3 December 2026 (PR #1005).

Branch: `17-3-4-caller-supplied-asynchronous-connector`.

## Purpose and scope

A downstream protocol author can already start a fully configured server and
obtain its ready loopback address. Today they must arrange cleanup themselves
if their login handshake fails. After this change they can write the following
excerpt. It stays `rust,ignore` because `configured_server`, `ProtocolClient`
and the login and logout methods belong to the downstream crate:

```rust,ignore
let (mut server, mut client) =
    spawn_wireframe_server_and_connect(configured_server, ProtocolClient::login).await?;
client.exchange_request().await?;
client.logout().await?;
server.shutdown().await?;
```

Here the downstream crate defines the client, login and logout. The new
function belongs to the companion crate `wireframe_testing`. The built-in
`WireframePair` continues to serve callers using the default client.
[Roadmap 17.3.3](../roadmap.md) supplied the running handle. This plan covers
17.3.4 through public, compile-time and real network evidence.

## Context and conformance basis

The baseline is `d6f9e463`.
[RFC 0001](../rfcs/rfc-0001-protocol-agnostic-test-harness-lifecycle.md)
§§5.4–5.6, 6, 7.1–7.3 and its November revision govern this work. Read the
revision with the original text: the server owns its supervisor. Explicit
shutdown requests a stop and awaits its drain. The listener can disappear while
a connection is still finishing a response. The
[17.3.3 plan](17-3-3-extract-protocol-agnostic-server-lifecycle-harness.md)
records the accepted lifecycle decisions and Table 1 of pair compatibility
cases. No separate terms of reference govern this item.

`wireframe_testing/src/server_harness/lifecycle.rs` implements
`spawn_wireframe_server` for a configured, unbound server. It reserves a
listener, installs readiness signalling and starts the server. Its companion
`handle.rs` owns exactly one shutdown control, exposes `local_addr()` and
applies the handle's drain timeout in `shutdown(&mut self)`. Dropping the
control requests stop synchronously. In `wireframe_testing/src/client_pair.rs`,
`start_pair` binds a supplied listener before spawning guarded startup, maps
startup errors, configures the client and awaits its connection.
`client_pair_errors.rs` preserves historical failure variants and messages. The
pair sets both timeouts to unbounded and closes the client before draining. The
new helper uses the ordinary lifecycle defaults (five seconds for readiness and
drain). The connector owns its connection timeout.

Consult the [client design](../wireframe-client-design.md) and
[companion crate architecture](../wireframe-testing-crate.md) for ownership.
Use the
[fragmentation design](../generic-message-fragmentation-and-re-assembly-design.md)
and [streaming design](../multi-packet-and-streaming-responses-design.md) to
distinguish message framing from the parked response used as a drain witness.
Apply the
[capability maturity criteria](../the-road-to-wireframe-1-0-feature-set-philosophy-and-capability-maturity.md)
through downstream evidence and the
[production resilience guide](../hardening-wireframe-a-guide-to-production-resilience.md)
through bounded waits and retained errors.

## Verification plan

Define the contract before choosing the implementation. Consider a single
invocation with one server value and one connector. Startup yields either a
failure or sole ownership of a ready handle at address A. A connector given A
yields a client or a primary failure P. Explicit shutdown of that handle yields
completed drain or secondary failure Q. These outcomes determine the following
observable obligations.

1. **Admission (RFC §§5.3–5.4, M1).** Startup failure returns the original
   lifecycle error and calls the connector zero times. After readiness call it
   once with exactly A. A fallible factory and an invocation counter exercise
   the first branch. A successful exchange, counter and equality with the
   returned handle's address exercise the second. Use an owned move-only
   capture to require one-shot callable support.
2. **Transfer (§§5.4, 7.2, M1–M2).** Success transfers both the same live
   server and the actual value produced by the connector. Closing a client with
   protocol-specific semantics belongs to its owner. Verify this with a typed
   acknowledgement, a framed reply and explicit client teardown followed by
   server shutdown. Replacing the custom codec with the default must break the
   wire-level assertion.
3. **Failure ordering (§§5.4, 7.1, M1).** On P, request stop and await the
   shutdown result before resolving the helper. A successful drain returns P
   with its variant and payload intact. A failed drain returns diagnostics
   identifying connect/P first and shutdown/Q second. Timeout means the wait
   reached its bound; in-flight work may still exist. Exercise both branches
   with a real server as described in M1. Match the typed single error and
   inspect both ordered causes in the combined error. Dropping the handle in
   place of awaiting shutdown must fail the parked-response test. Swapping the
   causes or losing either must fail the dual-error case.
4. **Interrupted caller (§5.3 revision, M1).** Dropping the owned future while
   connecting drops its handle and requests stop. Publish the ready address
   through a oneshot, park the connector, drop the owning pinned box and
   observe listener release within the existing helper's bound. No async
   destructor or completion diagnostic is available to a caller that cancels.
5. **Compatibility (§§5.5, 7.3, M1–M2).** Pair startup, error mapping, close
   order and inferred type survive the delegation. Retain the existing
   cancellation, factory failure, pair integration and behavioural cases.
   Compile both old calls and an unconstrained protocol client. A bound server
   must fail at the lifecycle argument. Discharge this with the normal
   companion UI suite and its positive control described in M2.

The representation relation is ownership: before transfer the future owns the
sole handle, after transfer the caller does. A completed error contains neither
handle nor client. Readiness, supervisor stop/drain semantics, Tokio polling a
driven future, and a working OS loopback interface are the external premises.
Separate listener and response observations test the distinction between stop
and drain. A timeout is a finite observation, not a liveness proof under
arbitrary scheduler starvation.

The case split above exhausts the new decisions for completed calls. Rust
ownership and typestate enforce the move and binding constraints. There is no
independent algebraic kernel, unbounded induction claim or new state machine to
prove with Verus or Kani. A model that postulates drain would assume the very
effect under test. Retain the existing generated lifecycle traces in
`tests/server_harness_lifecycle_props.rs` for repeated shutdown and
concurrency. Use deterministic integration witnesses for the new connector
branches. Reopen proof selection before implementation continues if the design
acquires policy over a range of states. Specify its premises, semantic lemmas
and executable refinement first. For an unbounded pure obligation, require zero
verification errors from `make run-verus VERUS_PROOF_FILE=path/to/proof.rs` on
the approved proof entrypoint. The current `make verus` is a stub. Never use
speculative trusted bodies or assumed conclusions.

## Constraints and interfaces

Expose one additive function in `server_harness/connector.rs`, re-exported
through `server_harness/mod.rs` and the non-Loom surface of
`wireframe_testing/src/lib.rs`. Its first argument is
`WireframeServer<F, T, Unbound, Ser, Ctx, E, Codec>`. Copy the existing
`spawn_wireframe_server` bounds exactly, including the envelope serialization
bounds, `T: Preamble` and `E: Packet + 'static`. Its second argument is
`Connect: FnOnce(SocketAddr) -> Fut`, where
`Fut: Future<Output = TestResult<C>>`. Return
`TestResult<(RunningWireframeServer, C)>`. Poll the future inline. The
connector, future and client need no additional lifetime, thread-safety,
cloning, debugging or teardown bounds. The caller supplies an unbound server
and leaves readiness signalling to the harness.

Keep pair signatures, startup panic translation, abort-on-cancel guard,
one-worker setup, unbounded waits and the existing public error enum intact.
Use existing test dependencies and, where needed, the authorized `googletest`
and `pretty_assertions` as dev-dependencies. Keep protocol fixtures in tests.
Follow the repository's 400-line source limit, Rust minimum version and feature
gates. No protocol crate dependency is needed.

## Plan of work and milestones

### M1. Implement ready-server composition and failure cleanup

After approval, capture the baseline gates below. Add the smallest failing
public test for the missing function before writing it. In
`wireframe_testing/src/server_harness/connector.rs`, call
`spawn_wireframe_server(server).await?`, then pass the ready handle to one
private operation shared with `start_pair`. This operation calls the closure
with `local_addr()`, awaits it, and transfers the tuple on success. On failure,
await `handle.shutdown()` once. Preserve the two error values until the caller
selects its error mapping. The generic API returns P unchanged on clean drain
and a contextual `TestError::Msg` containing P and Q on dual failure. The pair
keeps its original client error, including on dual failure. Keep bind errors
outside the pair startup-error mapper. Keep startup and its guard where they
are and delegate the ready-handle portion only. Pin the two dual-failure
projections with parameterized `rstest` cases.

Reuse `tests/server_harness_in_flight.rs`'s parked two-frame response. Have the
connector read frame one, transfer the live peer to the driver through a
oneshot, and fail with a distinguishable typed sentinel. Pin the actual helper
future in the driver and race it against listener release, failing on early
return. Once the listener refuses connections while the response is parked,
poll that same future directly and require pending. Polling a spawned task
handle would allow scheduler delay to mask an early return. Release the stream,
observe frame two, close the peer, and require the original error within a
bounded outer deadline. For the dual case, drive the same private operation
with a real handle configured using `spawn_wireframe_server_with_options` and a
short drain bound. Hold the response through expiry, inspect both causes, then
release the fixture and finish its peer. Keep the watchdog longer than the
drain timeout. Synchronize by events, with timeouts only to bound failure.
Exercise early startup failure and cancellation as specified above.

Run the new focused integration target, the companion unit tests and the
existing pair targets before the milestone gates. Confirm negative controls
against the production branch logic locally and restore the correct code. M1
ends with one working public entrypoint and passing compatibility tests.

### M2. Exercise the API from downstream Rust and pin its types

Use the root integration crate as a downstream consumer, importing only public
library APIs. Reuse `tests/common/tagging_codec.rs::TaggingCodec` on the
server: its request framing accepts ordinary length-delimited input and its
response carries an extra tag. Reuse the typed handshake patterns in
`tests/fixtures/client_preamble/`. Configure a typed server preamble with a
success hook that acknowledges the observed version. Inside the supplied
closure call `WireframeClientBuilder::new().with_preamble(...)` (changes the
builder type), read and validate the acknowledgement, and install an
`after_receive` hook that records and strips the actual response tag before
decoding. Return a caller-defined protocol client with its own request and
close methods. Exercise a routed request with a distinguishable reply and
assert the version, acknowledgement, tag and decoded reply. Bound every
handshake and I/O step. A default-codec substitution must fail even if the
payload decoder happens to accept trailing bytes.

Add fallible fixtures, steps and scenario bindings alongside their
`client_pair_harness` counterparts in `tests/{fixtures,steps,scenarios}/`,
registered through the existing BDD module tree. Reuse the protocol exchange
and failure setup across test layers. Use `googletest` for typed conditions and
diagnostic substrings and `pretty_assertions` for structured expected versus
observed protocol values. Suggested executable scenarios for
`tests/features/server_connector.feature`:

```gherkin
Feature: Connect a protocol client to a ready server
  Scenario: A versioned client exchanges a tagged reply
    Given a loopback server with a typed login hook and a tagging codec
    When the caller's connector logs in and sends a framed request
    Then the client observes the negotiated version and the tagged routed reply
    And the caller can close the client and drain the server

  Scenario: A connector rejects the handshake
    Given a ready server whose handshake the client will reject
    When the connector reports its handshake error
    Then the caller receives the original connector failure
    And the captured server address refuses new connections
```

Add `wireframe_testing/tests/connector_ui.rs` under the normal non-Loom
configuration, following `tests/compile_error.rs` and the companion
`loom_api_surface.rs` fixture layout. In pass cases type-check async bodies
with empty `main` functions. Let each retained helper infer its result before
passing it to a function accepting exactly `WireframePair`. Pin an arbitrary
non-Clone client holding a borrowed value and an `Rc`, with a move-only closure
and a future retaining its non-Send capture across an await. Pass the resulting
tuple to a function expecting that exact client and handle. The pass binaries
execute, so keep sockets out of `main`. For the negative case bind an otherwise
valid server and pass it to the new function. Remove only the bind step in a
local positive control. Review the generated adjacent `.stderr` on the pinned
compiler. Minimize the fixture until the full normalized output isolates the
Bound/Unbound mismatch. Trybuild compares the full output; deleting diagnostic
lines by hand breaks the test. See the
[upstream trybuild workflow](https://docs.rs/trybuild/).

Add the companion target to `make test-ui`; preserve its existing normal and
Loom cases. Confirm discovery through `make test-wireframe-testing` and
`make test-bdd`, including both new scenario names. Run `make test-ui` and the
milestone gates. M2 ends with runtime and compile-time downstream evidence. The
checked-in trybuild diagnostic is the required snapshot. No multiformat output
contract calls for an additional insta snapshot.

### M3. Document the contract and close the roadmap entry

Add a compilable connector example and a failure-cleanup description to
[the users' guide](../users-guide.md). Explain ready-handle composition,
cancellation, dual errors and use of the shared operation in the companion
crate architecture and client design. Correct the pair lifecycle description
where it still describes an abortable server task. Record the settled error
decision against RFC §11 in its revision notes. If implementation requires a
substantive architectural departure, obtain approval, record an ADR following
the [documentation style guide](../documentation-style-guide.md), and link it
from the design. Document the public-fixture reuse strategy, focused UI command
and diagnostic refresh in [the developers' guide](../developers-guide.md). Link
rustdoc examples to the public entrypoint and run `make test-doc`. Only after
M1–M3 evidence is complete mark **17.3.4** done in the roadmap, retain the
surrounding entries, rerun the gates and record the commit and terminal results
here.

## Concrete steps, acceptance and recovery

Work from the repository root. Read `AGENTS.md`. Navigate with Leta
(`leta workspace add "$PWD"`) and CodeGraph. Consult the Leta, Rust Router,
Rust verification, Kani, Verus and ExecPlans skills when revisiting boundary or
proof decisions. Use Firecrawl for upstream documentation questions. Use these
guides to build the fixtures:

- [Share setup with rstest fixtures](../rust-testing-with-rstest-fixtures.md).
- [Inject dependencies into tests](../reliable-testing-in-rust-via-dependency-injection.md).
- [Bind behavioural scenarios](../rstest-bdd-users-guide.md).
- [Keep executable examples concise](../rust-doctest-dry-guide.md).

For baseline and each approved implementation milestone, run relevant focused
suites before and after the change, then run the following gates serially. Use
the shared Cargo cache and compile admission. Capture complete logs, for
example with this Bash loop. Each command must exit zero:

```bash
set -eo pipefail
branch=$(git branch --show-current)
for gate in check-fmt lint test; do
    make "$gate" 2>&1 | tee "/tmp/$gate-wireframe-$branch.out"
done
```

After documentation edits run `make fmt` first, then include
`make markdownlint` and `make nixie` in the sequential gates. Inspect the diff
for formatter spillover. For local red/green iteration use
`cargo test -p wireframe_testing --test connector_ui`, the affected root
integration target and `make test-bdd`. Retain existing lifecycle property
tests in the workspace gate. At each plateau record failures that proved the
tests sensitive, the final commands, results and any design changes. Commit the
green milestone as a rollback point. Repair from the preceding green plateau if
necessary. Regenerate only a reviewed UI fixture on a compiler change. Retain
the working failure and log until it is understood.

## Tolerances

Measure from the approved implementation base (record its SHA before M1). Use
the following after staging intended files so additions are visible:

```bash
git diff --numstat "$base" -- . ':(exclude)docs/execplans/**'
git diff --name-only "$base" -- . ':(exclude)docs/execplans/**' | wc -l
```

Budget 25 files, 1,000 net code lines, 40 net configuration lines and 220 net
documentation lines. Sum additions minus deletions separately: manifests and
lockfile are configuration, Markdown is documentation, all other files
(including Gherkin, UI stderr and Make rules) are code. The predecessor
exceeded its 1,500-line and 26-file limits when lifecycle and property fixtures
grew. Here the core reuses that implementation. The allowance includes roughly
150 lines for core and pair, 350 for network and timing fixtures, 260 for BDD,
140 for UI and 100 contingency. Configuration covers dev-dependencies and
documentation covers the two guides, component design, RFC revision and
roadmap. Record and seek approval for a breached budget, a new public option,
changed pair contract, root runtime change or new runtime dependency. Retain a
failing negative control if its repair requires changing an approved
obligation. Waiting for compiler admission consumes no retry.

### Tolerance outcome (2026-12-03)

Measured on the delivered tree against the rebased target `63387a6a` with the
commands above (earlier rebase bases were `62188f48`, `ebca7a33`, `56b0ab58` and
`bfb3b1d8`; the pre-rebase implementation base was `9fee5ca4`):

- files: 35 (budget 25)
- code: +1,992 / -144 = net 1,848 (budget 1,000)
- configuration: net 0 (budget 40)
- documentation: +240 / -63 = net 177 (budget 220)

The file and code-line budgets are breached; the configuration and
documentation budgets hold. The overage is the planned evidence set plus the
pair-level connect-failure coverage the round-2 completeness assessment
required: the shared parked-response fixture and connector unit-test module,
the tagged-codec behavioural world, the trybuild pass and compile-fail
fixtures, the nextest policy and two contract updates the new nested compiler
driver requires, the private pair seam with its two controlled-failure cases,
the public-helper dual-failure case, the public-path preamble failure case, the
two projection property cases required by the pre-merge check, and the
repository-mandated rustdoc on all of it. No new public option, pair contract
change, root runtime change or runtime dependency was introduced. Operator
ratification of the breach is requested in the PR description; the interactive
approval request could not be delivered in this session. On 6 December 2026 the
operator directed this branch to be merged, ratifying the recorded breach.

## Risks

- High impact, plausible: listener release alone falsely passes a drop-only
  implementation. Use the parked response and pending observation in M1.
- High impact, plausible: routing pair startup through the default public
  entrypoint changes timeouts or error variants. Share only ready-server
  composition and preserve the existing startup tests.
- Moderate impact, plausible: unrelated diagnostics obscure the typestate
  error. Start with a compiling witness and introduce one invalid argument.

## Progress

- [x] Surveyed the landed prerequisite, test targets and RFC revision.
- [x] Reviewed the design with the architecture, alternatives, types,
  reliability, performance and maintainability panel.
- [x] (2026-12-03) Explicit user approval obtained; implementation authorized.
- [x] (2026-12-03) Baseline gates on `9fee5ca4` are green: `make check-fmt`,
      `make lint`, `make markdownlint`, `make nixie`, `make test-doc` and
      `make test` each exited 0. Logs:
      `/tmp/baseline-<gate>-wireframe-17-3-4-caller-supplied-asynchronous-connector.out`.
      The completed `make test` attempt reported 116 `test result: ok` suites
      and no failures; an earlier attempt stopped by the harness budget was
      superseded on the warm build.
- [x] (2026-12-03) M1. Ready-server composition and failure cleanup:
      `spawn_wireframe_server_and_connect` and the shared `connect_ready`
      operation are implemented; `start_pair` delegates the ready-handle
      portion and keeps its startup guard, unbounded waits and error mapping.
      Focused evidence: `cargo test --test server_connector` (four cases),
      `cargo test -p wireframe_testing --lib server_harness::connector`
      (seven projection and real dual-failure cases), `cargo test --test
      client_pair_harness --test server_harness_lifecycle` (seven plus seven),
      `cargo test --test server_harness_in_flight` (six), and the pair
      cancellation case. Focused Clippy on the companion and root test
      targets is clean. Negative controls: a drop-only cleanup fails with
      "the helper returned before the response was parked", and swapped causes
      fail both ordering cases and the real dual-failure case.
      M1 gates on the working tree were green: `make check-fmt`, `make lint`
      (rustdoc, Clippy, Whitaker, interrogate, yamllint and actionlint),
      `make typecheck`, `make test` (117 `test result: ok` suites, no
      `FAILED`), `make test-doc` (116 passed, 0 failed), `make markdownlint`
      and `make nixie`; logs live under `/tmp/m1-<gate>-...out`.
      The local CodeRabbit CLI review (0.9.7) of `9fee5ca4..ef704b64`
      completed with zero findings and covered exactly the nine M1 paths.
- [x] (2026-12-03) M2. Protocol-generic runtime and compile-time evidence:
      `tests/features/server_connector.feature` binds two scenarios through
      `tests/fixtures|steps|scenarios/server_connector*`. The success scenario
      negotiates version 7 through a typed preamble, reads the connector's
      acknowledgement, strips the tagging codec's `WRAP_TAG` in an
      `after_receive` hook, and compares the echoed envelope; the rejection
      scenario preserves the connector's sentinel and proves the captured
      address is refused. `wireframe_testing/tests/connector_ui.rs`
      pass-checks the retained pair inference and an arbitrary borrowed,
      non-`Send` client, and compile-fail-checks a bound server on the pinned
      compiler. Discovery: `make test-bdd` (266 passed), the focused
      `cargo test -p wireframe_testing --test connector_ui` under default and
      all features, and the workflow-contract suite. Negative controls: making
      the codec behave like the default fails the success scenario's tag and
      reply assertion; removing the bind makes the compile-fail fixture compile
      ("Expected test case to fail to compile, but it succeeded.").
      M2 gates on the working tree were green after one repair. The first
      `make test-workflow-contracts` run found that the new companion trybuild
      target had no nextest override. `.config/nextest.toml` gained the
      `connector_ui` eight-minute override and its warm-up script, and the two
      nextest contracts now pin both trybuild drivers; the re-run passed (535
      tests). The other nine gates passed on the first run: `make check-fmt`,
      `make lint`, `make typecheck`, `make test` (118 suites, no `FAILED`),
      `make test-doc`, `make test-ui`, `make test-wireframe-testing`,
      `make markdownlint` and `make nixie`.
      The local CodeRabbit CLI review (0.9.7) for M2 first hit the shared
      account's review quota (`waitTime=43 minutes`); the documented backoff
      sampled 72 minutes and the single retry completed (`review_completed`,
      zero findings) over the exact 17-file M2 diff.
- [x] (2026-12-03) M3. Documentation and roadmap closure: the users' guide
      gains the caller-supplied connector contract and failure-cleanup
      description; the companion architecture and client design describe the
      ready-handle composition, cancellation and dual errors and correct the
      pair lifecycle text that still described an abortable server task; the
      developers' guide records the connector UI harness, the shared fixtures,
      the snapshot refresh and the updated nextest allowances; RFC 0001 gains
      the settled §11 decision in a dated revision note; and **17.3.4** is
      checked in the roadmap. Final gates on the rebased candidate were green:
      `make check-fmt`, `make lint`, `make typecheck`, `make test` (121
      `test result: ok` suites, no `FAILED`), `make test-doc`,
      `make test-ui`, `make test-wireframe-testing`,
      `make test-workflow-contracts` (601 passed),
      `make test-documentation-contracts` (155 passed), `make markdownlint`
      and `make nixie`; logs live under `/tmp/m3-<gate>-...out`.
      The local CodeRabbit CLI review (0.9.7) of `15650a34..e67aa3ca`
      completed with zero findings over the exact 11 M3 files.
- [x] (2026-12-03) ExecPlan completeness assessment (CodeRabbit issue comment
      7376412631, Assessment-ID `wf-17-3-4-ece3f0c9-execplan`, assessed head
      `ece3f0c9`, base `bfb3b1d8`). Verdict: M1-M3 substantially implemented,
      with no implementation correctness defect found in the connector or pair
      paths. Reconciled:
      (1) the cleanup guarantee now states the configured drain bound (five
      seconds by default) and the timed-out outcome in the helper rustdoc, the
      module rustdoc, the users' and testing-crate guides, the client design
      and the RFC revision note;
      (2) the rejection scenario now requires the connector's exact message, so
      a combined connector-and-shutdown error cannot pass;
      (3) the migration guide signposts the helper in "Adopt what is new" and
      in the lifecycle-harness section;
      (4) the exact tested candidate is recorded with the final gate evidence.
      The remaining finding, operator ratification of the tolerance breach, is
      requested in the PR description and remains the operator's decision.
      The assessment also noted that hosted checks passed at the assessed head.
- [x] (2026-12-03) ExecPlan completeness assessment, round 2 (CodeRabbit issue
      comment 7377928050, Assessment-ID
      `wf-17-3-4-db3c8256-execplan-r2`, assessed head `db3c8256`, base
      `56b0ab58`). Verdict: M1-M3 substantially implemented, with no
      implementation correctness defect in the connector or pair paths.
      Reconciled:
      (1) the pair's connect-failure path now has pair-level coverage through
      the private `start_pair_with` seam: one case proves the unbounded drain
      is awaited before the client's error is returned, and one proves a dual
      failure still returns the client's own error; the negative controls
      (drop-only cleanup, combined-error projection) each fail their test;
      (2) the users' guide now qualifies the connector-error sentence with the
      clean-drain condition;
      (3) the tolerance outcome above records the updated candidate counts
      against `56b0ab58`;
      (4) operator ratification of the breach remains requested in the PR
      description and is the operator's decision.
      The exact gated candidate for this round is commit `951afc42` (tree
      `253679ab`, base `56b0ab58`); the full 13-gate suite ran on that tree and
      hosted CI passed on it. This evidence paragraph is the only tracked
      change after the gated tree, and only the Markdown gates were re-run for
      it.
- [x] (2026-12-03) ExecPlan completeness assessment, round 3 (CodeRabbit issue
      comment 7380942863, Assessment-ID
      `wf-17-3-4-10749222-execplan-r3`, assessed head `10749222`, base
      `56b0ab58`). Verdict: no correctness defect in the connector or pair
      paths. Reconciled:
      (1) `tests/server_connector.rs` now holds a parked request through the
      public helper's default five-second drain and asserts that the combined
      `TestError::Msg` names the connector cause before the shutdown cause;
      replacing the public projection with `into_primary` fails that test;
      (2) the scenario, step and UI pass-fixture modules now explain their
      roles and their relationships to the behavioural and UI harnesses;
      (3) the developers' guide replaces the stale `ServerShutdownHandle` text
      with the pair's ready-handle boundary and the `start_pair_with` seam;
      (4) the pair-level tests inject the production `TestError::Client`
      variant rather than a synthetic message;
      (5) the tolerance outcome records the updated figures;
      (6) operator ratification remains requested in the PR description.
      The exact gated candidate for this round is commit `9a5ba1f0` (tree
      `4742bd0f`, base `56b0ab58`); the full 13-gate suite ran on that tree and
      hosted CI passed on it. This evidence paragraph is the only tracked
      change after the gated tree, and only the Markdown gates were re-run for
      it.
- [x] (2026-12-03) ExecPlan completeness assessment, round 4 (CodeRabbit issue
      comment 7383417800, Assessment-ID
      `wf-17-3-4-ca08b02b-execplan-r4`, assessed head `ca08b02b`, base
      `56b0ab58`). Verdict: no correctness defect in the connector or pair
      implementation. Reconciled:
      (1) the public-helper dual-failure test now asserts the exact combined
      message, including the runtime's timeout diagnostic after the shutdown
      marker, not only the marker;
      (2) the pair test rationale is corrected, and a public-path case drives
      the production `builder.connect` through `with_preamble(())` and a
      failing `on_preamble_success`, which surfaces as
      `ClientError::PreambleRead`;
      (3) the tolerance outcome records the updated figures;
      (4) operator ratification remains requested in the PR description.
      The exact gated candidate for this round is commit `07edeb26` (tree
      `d823a048`, base `56b0ab58`); the full 13-gate suite ran on that tree and
      hosted CI passed on it. This evidence paragraph is the only tracked
      change after the gated tree, and only the Markdown gates were re-run for
      it.
- [x] (2026-12-03) ExecPlan completeness assessment, round 5 (CodeRabbit issue
      comment 7385912037, Assessment-ID
      `wf-17-3-4-5b1c759a-execplan-r5`, assessed head `5b1c759a`, base
      `56b0ab58`). Verdict: M1-M3 implemented with no remaining in-scope
      correctness defect or implementation omission; the round-4 gaps are
      addressed. The saved Testing, Module-Level Documentation and Developer
      Documentation checks report Passed. The only remaining decision is
      operator ratification of the tolerance breach, submitted in the PR
      description.
- [x] (2026-12-03) Rebased onto `ebca7a33` after main's nextest warm-up change.
      The `.config/nextest.toml` conflict was resolved by keeping main's
      Make-target convention: the connector UI warm-up now runs
      `make prepare-connector-ui` with no kill timer, the connector test
      override remains 60 s x 8, and the resolved guide describes both.
      The exact gated candidate for this round is commit `f412e7a1` (tree
      `cbb6137d`, base `ebca7a33`); the full 13-gate suite ran on that tree and
      hosted CI passed on it. This evidence paragraph is the only tracked
      change after the gated tree, and only the Markdown gates were re-run for
      it.
- [x] (2026-12-03) Formal CodeRabbit review (review 6174819437, submitted on
      the pre-rebase head `5b1c759a`) requested one change: the clean-drain
      projection cases asserted only the message, so an IO primary projected
      to `Msg(SENTINEL)` would have passed. The cases now carry a typed
      `PrimaryKind` and require the projected variant to match the input kind,
      keeping the message checks. Negative control: a projection that rewrites
      the IO primary to `Msg(SENTINEL)` fails `case_2_io` while the message
      case still passes.
- [x] (2026-12-06) Reconciled the saved pre-merge warnings. The status line
      above records the delivered state, and
      `wireframe_testing/src/server_harness/connector_tests.rs` gains two
      `proptest` cases over generated messages: dual-failure ordering for
      disjoint causes, and clean-drain preservation for both variants in both
      projections. The operator directed the merge on 6 December 2026,
      ratifying the recorded tolerance breach.
- [x] (2026-12-06) Rebased onto `62188f48` after main advanced. The replay was
      patch-identical for every commit; the four registration lines in
      `tests/fixtures/mod.rs`, `tests/scenarios/mod.rs`, `tests/steps/mod.rs`
      and `tests/documentation_examples_tests.rs` were restored explicitly
      after a semantic merge driver auto-resolved them away. The exact gated
      candidate is commit `974ff545` (tree `a12c7a65`, base `62188f48`); all 13
      gates passed on that tree and hosted CI, CodeScene and the security
      checks passed on it. Gate logs:
      `/tmp/r8-<gate>-wireframe-17-3-4-caller-supplied-asynchronous-connector.out`.
      This evidence paragraph is the only tracked change after the gated tree,
      and only the Markdown gates were re-run for it.
- [x] (2026-12-07) Rebased again onto `63387a6a` after main advanced six
      commits. The replay was patch-identical; the four registration lines in
      `tests/fixtures/mod.rs`, `tests/scenarios/mod.rs`, `tests/steps/mod.rs`
      and `tests/documentation_examples_tests.rs` were restored once more
      after a no-op merge-driver override silently dropped them. All 13 gates
      were re-run on the rebased tree; logs:
      `/tmp/r9-<gate>-wireframe-17-3-4-caller-supplied-asynchronous-connector.out`.

## Surprises and discoveries

The companion already depends on trybuild and already participates in the
workspace test and doctest gates. Its existing dedicated UI target tests
exports under Loom; the connector needs a normal-build target. The pair retains
a guarded startup task for panic translation even though the running handle
itself owns a shutdown control.

The first `assert_dual_failure` shape tripped CodeScene's Bumpy Road rule at
two conditional constructs. Splitting it into single-condition helpers restored
a 10.00 file health score without a suppression. The workspace's deny-level
`shadow_reuse` lint also required distinct bindings for cloned `Arc`s, the
running handle returned by `connect_ready`, and the connector closure's address.

The connector UI harness needs its own normal-build trybuild target because the
existing companion target is gated under `cfg(loom)`; its crate-level
`cfg(not(coverage))` gate also extends the coverage-guard contract's exact
harness set. The workflow-contract suite additionally requires a nextest
override for every non-Loom trybuild target, and its timeout contract pinned
exactly one override; the new target therefore required both a policy entry and
a contract update. The behavioural fixture's first shape constructed
`tokio::time::timeout` before entering its runtime and panicked with "there is
no reactor running"; the timeout now wraps the future inside the `block_on`
closure.

The estate's local CodeRabbit CLI quota was exhausted during the M2 review
(`waitTime` 43 minutes). The documented backoff sampled 72 minutes; the single
retry then completed with no findings over the exact 17-file M2 diff.

## Decision log

- D1 (planning review). Await the existing bounded drain and keep the typed
  primary error until the API boundary. The pair's historical error contract
  motivates a separate projection for a dual failure. Record both causes for
  the generic caller.
- D2 (planning review). Use the existing tagging codec, an observed tag and a
  typed acknowledgement. This exercises the wire path without duplicating a
  downstream protocol implementation or requiring an arbitrary-codec setter on
  the default client builder.
- D3 (planning review). Distinguish cancellation, graceful completion and
  timeout using public network effects. Solver models would require trusted
  assumptions about the network and runtime effects under test.
- D4 (implementation). The shared ready-handle operation returns an
  unprojected `ConnectFailure { primary, shutdown }`. The generic helper maps a
  clean drain to `primary` and a dual failure to
  `TestError::Msg("connector failed: <P>; server shutdown also failed: <Q>")`;
  the default-client pair maps to `primary` only. This implements D1 without a
  new error variant.
- D5 (implementation, reuse). The parked two-frame response moved from
  `tests/server_harness_in_flight.rs` to `tests/common/parked_response.rs`, so
  `tests/server_connector.rs` reuses it rather than copying it.
- D6 (implementation, fixtures). The behavioural world defines a local
  one-field `ConnectorAck` for the server's typed acknowledgement instead of
  extending the shared `ServerAck`; `TestPreamble` is still reused from
  `tests/fixtures/client_preamble/`, whose module stays untouched.
- D7 (implementation, coverage gate). `wireframe_testing/tests/connector_ui.rs`
  carries a crate-level `cfg(not(coverage))` gate, so the coverage-guard
  contract's exact harness set gains that path, keeping the nested trybuild
  driver out of the instrumented coverage run as for the root and Loom
  harnesses.
- D8 (implementation, nextest policy). The workflow-contract suite requires
  every non-Loom trybuild target to have a nextest override, while the timeout
  contract pinned exactly one override. `.config/nextest.toml` gains a
  `connector_ui` override and warm-up script, and both nextest contracts are
  updated so each trybuild driver keeps the same finite eight-minute budget.
- D9 (assessment repair). The cleanup guarantee is documented as a bounded
  drain, not an absolute one: the handle's configured shutdown timeout applies
  (five seconds by default), a timed-out drain is a drain failure reported
  second in the combined error, and in-flight work may outlive the call. The
  rejection scenario asserts the connector's exact message so a combined
  connector-and-shutdown error cannot satisfy it.

## Outcomes and retrospective

Roadmap item 17.3.4 is delivered on branch
`17-3-4-caller-supplied-asynchronous-connector` (PR #1005). M1 delivered
`spawn_wireframe_server_and_connect` and the shared `connect_ready` operation,
with the default-client pair delegating the ready-handle portion. M2 delivered
the tagged-protocol behavioural scenarios and the companion compile-time
contracts, plus the nextest coverage policy the new nested driver requires. M3
delivered the consumer and contributor documentation and closed the roadmap
entry.

Acceptance mapping:

- Admission: `tests/server_connector.rs` proves a failed startup calls the
  connector zero times and a ready server passes exactly its address once.
- Transfer: the success behavioural scenario negotiates the typed login,
  records the acknowledgement and tag, and compares the echoed envelope; the
  client closes before the server drains.
- Failure ordering: the public parked-response case proves the helper awaits
  the drain and returns the typed connector error; the companion dual case
  proves the drain bound is reported second in the combined message.
- Interruption: the cancellation case drops the pinned helper future and
  observes listener release.
- Compatibility: the pair integration, factory-failure, panic-translation and
  cancellation suites stay green; the trybuild pass fixture pins
  `WireframePair` inference and an arbitrary borrowed, non-`Send` client.

Proof inventory: not applicable. No CrossHair, Kani, Verus, LemmaScript or
comparable proof is introduced or materially changed; the obligations are
ownership and network effects discharged by the runtime and compile-time cases
above.

Terminal evidence: the final candidate `974ff545` (tree `a12c7a65`, base
`62188f48`) passed all 13 commit gates, hosted CI (build-test 21m42s), the
CodeScene delta and the security checks; the same patch content was re-gated
after the rebase onto `63387a6a` with logs
`/tmp/r9-<gate>-wireframe-17-3-4-caller-supplied-asynchronous-connector.out`.
The local CodeRabbit CLI milestone reviews are recorded in the Progress
section. The merge belongs to PR #1005.

Revision (2 December 2026): initial approval draft, incorporating the Wyvern
survey and community review of ownership, drain evidence, diagnostic
compatibility and the downstream protocol fixture.
