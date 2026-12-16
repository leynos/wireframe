# Verify retained-lease protocol-gate release after cancellation (#943)

This ExecPlan (execution plan) is a living document. The sections `Constraints`,
`Tolerances`, `Risks`, `Progress`, `Surprises & discoveries`, `Decision log`,
`Outcomes & retrospective`, `Conformance basis`, and `Verification plan` must
be kept up to date as work proceeds.

Status: COMPLETE — verification delivered and validated on 16 December 2026
(draft PR [#1100](https://github.com/leynos/wireframe/pull/1100)).

Branch:
`issue-943-cancelled-pooled-operation-strands-the-retained-lease-s-protocol-gate`

Roadmap item: none. This work closes the liveness follow-up recorded in ADR 013
and tracked by [#943](https://github.com/leynos/wireframe/issues/943).

## Purpose / big picture

A caller that acquires one `PooledClientLease` and reuses it for several
operations must be able to cancel an operation and carry on with the same
lease. Before the fix recorded under
[#827](https://github.com/leynos/wireframe/issues/827), cancelling a
whole-request `call` (or a `send`, or a `call` blocked in `slot.checkout`) left
the slot's protocol-gate permit stored in the lease's `pending_response_permit`
mutex. The next operation on that lease saw no pending reply, asked the
size-one gate for a permit again, and waited on capacity the lease already
held. Every other lease on the slot blocked behind it until the lease was
dropped.

The fix already landed: `ProtocolPermitGuard`
(`src/client/pool/lease/permit_guard.rs`) releases the stored permit when a
cancelled operation leaves `pending_responses == 0`, and `admit_operation`
reuses a stored permit when no reply is pending. This plan is **verification
only**. It establishes, with the reproductions named in the issue, that the
retained lease makes progress after cancellation and that the gate is released
rather than merely borrowed-and-returned on lease drop.

Observable outcome: run

```plaintext
cargo test --lib --all-features client::pool::lease::tests
```

and see the retained-lease cancellation cases pass, including a cancelled
split-phase `send` and a cancelled whole-request `call` followed by a second
operation on the same lease.

## Constraints

- No production behaviour changes. The permit guard, its declaration order in
  `dispatch_on_connection`, and `admit_operation`'s reuse rule stay as they are
  unless a test proves a defect.
- The public API of `PooledClientLease` and `ClientPoolConfig` is unchanged.
- Scheduler, admission limits, and metrics names are unchanged.
- Existing cancellation tests and the `client_pool.feature` scenario remain
  valid and keep passing.
- `src/client/pool/lease/mod.rs` is 378 lines and `slot.rs` is 394; both sit
  near the 400-line repository limit, so changes go in
  `src/client/pool/lease_cancellation_tests.rs` rather than in production
  modules.
- Tests follow the repository rules: no in-process environment mutation, no
  `.expect()` in non-test helpers, `TestResult` returns rather than assertion
  panics where the harness requires it.
- Markdown is wrapped at 80 columns; `make check-fmt` and `make markdownlint`
  (which depends on `make spelling`) gate documentation.

## Tolerances (exception triggers)

- Files: stop and escalate if more than 6 non-ExecPlan files change.
- Code: stop and escalate above 150 net lines.
- Documentation: stop and escalate above 80 net lines, excluding ExecPlan
  files.
- Interface: stop and escalate if any public API change is needed.
- Dependencies: stop and escalate if a new dependency is needed.
- Architecture: stop and escalate if the fix requires changing the
  permit-owning design in ADR 013.
- Iterations: stop and escalate if the retention tests still fail after three
  evidence-backed attempts to explain the failure.

## Risks

- Risk: the issue's reproductions are already covered by existing tests, so
  this change adds no new evidence. Severity: medium. Likelihood: medium.
  Mitigation: map each reproduction to an existing test first, then add only
  the genuinely uncovered shapes (cancelled split-phase `send`; cancelled call
  with `max_in_flight_per_socket(1)`).
- Risk: a timing-based test flakes on a saturated host. Severity: medium.
  Likelihood: medium. Mitigation: use the fixture's `Notify` signals rather
  than sleeps, and bound every await with `GRACE`.
- Risk: negative-control (reverting the guard) leaves the tree dirty.
  Severity: low. Likelihood: low. Mitigation: seed the fault with a temporary
  edit, record the transcript, and restore with `git checkout --`.

## Progress

- [x] (2026-12-16) Reconnaissance: located the guard, the fix commit
      `8c780924`, the ADR 013 addendum, and existing cancellation tests.
- [x] (2026-12-16) Branch renamed and Lody session titled; session link posted
      to #943.
- [x] (2026-12-16) `EP-M1` Mapped the issue's reproductions to existing
      coverage and added the uncovered shapes: the same-lease regression is now
      a `call`/`send` table at `max_in_flight_per_socket(1)`.
- [x] (2026-12-16) Rebased onto `origin/main` at `3e4da2f5` and pushed the
      branch; opened draft PR
      [#1100](https://github.com/leynos/wireframe/pull/1100).
- [x] (2026-12-16) `EP-M1` validation: `cargo test --lib --all-features
      client::pool::lease` passed, 8 tests, including both new rows
      `cancelled_checked_out_call_allows_same_lease_to_progress::case_1_whole_call`
      and `::case_2_split_phase_send`.
- [x] (2026-12-16) `EP-M2` Negative control: with `ProtocolPermitGuard::drop`
      made a no-op and the `admit_operation` reuse clause removed, both rows
      failed with `Error: Timeout(Elapsed(()))` — the issue's reported symptom.
      Both files were restored with `git checkout --`.
- [x] (2026-12-16) Deterministic gates on the final head: `make check-fmt`
      passed (`cargo fmt` clean, `mdtablefix` 166 files unchanged); `make lint`
      passed (rustdoc built, Clippy finished with zero warnings or errors,
      Whitaker ran over `--workspace --all-targets --all-features` with exit 0
      and no findings); `make markdownlint` passed (0 issues, spelling gate
      produced no diff).
- [x] (2026-12-16) Focused test run `cargo test --lib --all-features
      client::pool::lease` passed 8/8. Because the local full `make test` is
      starved behind heavy shared-host compile queues, the full suite runs on
      the hosted `build-test` CI job for the milestone commit, which is the
      gate of record.
- [x] `EP-M3` Documentation and delivery closure: changelog, ADR 013 addendum,
      and this ExecPlan updated; branch pushed; PR
      [#1100](https://github.com/leynos/wireframe/pull/1100) marked ready.

## Surprises & discoveries

- Observation: the fix for this issue already exists on `main` as part of the
  #827 change (`8c780924`, PR #1036), including a dated ADR 013 addendum that
  explicitly states the #943 follow-up is closed. Evidence:
  `git log --oneline -- src/client/pool/lease/permit_guard.rs`. Impact: the
  plan is verification only; no production edit is expected.

## Decision log

- D1. Decision: treat this as a verification plan and add tests rather than
  production code. Rationale: the guard is present, correct, and documented;
  the remaining obligation named by the issue is regression coverage for the
  retained lease, which is exactly what the issue asks for. Date/Author:
  2026-12-16, agent.
- D2. Decision: extend the existing same-lease regression into an `rstest`
  table rather than adding tests under the issue's literal names. Rationale:
  the existing test already proves the same lease progresses after a cancelled
  `call`; duplicating it would add no evidence. The genuinely uncovered shapes
  are the split-phase `send` follow-up, which becomes a second row, and the
  `max_in_flight_per_socket(1)` configuration, which becomes the builder value.
  Date/Author: 2026-12-16, agent.
- D3. Decision: keep the `max_in_flight` dimension out of the table and set it
  once in the shared builder call. Rationale: `admit_operation` and the permit
  guard do not branch on `max_in_flight_per_socket`, so a per-row dimension
  over it would be vacuous. The single-flight value is the issue's reproduction
  and is now the value the same-lease test uses; the second-lease and checkout
  tests keep 2 because they need two admitted callers. Date/Author: 2026-12-16,
  agent.

## Outcomes & retrospective

The #827 fix is confirmed correct against the reproductions #943 records. The
same-lease regression now covers a follow-up `call` and a follow-up `send` at
`max_in_flight_per_socket(1)`, and every row also proves the cancelled socket
was replaced. The negative control timed out at the second operation with both
halves of the fix reverted, so the coverage detects the defect.

Lesson: the #827 change added regressions but ran them at
`max_in_flight_per_socket(2)` and only re-issued a `call`, so the issue's exact
single-flight configuration and its `send` follow-up were covered only by
inspection, not by a test. When a fix cites a reproduction, encode that
reproduction's configuration literally.

No upstream assumption was falsified, so the conformance basis is unchanged.

## Context and orientation

`PooledClientLease` (`src/client/pool/lease/mod.rs`) holds four relevant pieces
of state: an admission `_permit` for the lease's lifetime, an `AtomicUsize`
`pending_responses` count of unread split-phase replies, and a
`Mutex<Option<OwnedSemaphorePermit>>` `pending_response_permit` storing the
slot's protocol-gate permit.

Each operation runs through `dispatch_on_connection`. It first creates a
`ProtocolPermitGuard` around the locked permit slot, then calls
`admit_operation`, which acquires the slot's protocol gate unless a reply is
already pending or a permit is already stored. It then checks out the socket,
runs the operation, disarms the connection, updates the pending count, and calls
`finish_protocol_permit`, which drops the permit unless the socket must stay
reserved for a pending reply.

Cancellation unwinds instead of reaching the completion path. Declaration order
matters: the guard is created before the checkout binding, so dropping the
future first drops the armed `SlotConnection` (`src/client/pool/slot.rs`),
which marks the socket broken and clears `pending_responses`, and only then
drops the guard, which releases the permit when the count is zero. A blocked
checkout cancelled while a split-phase reply is pending keeps its positive
count and therefore keeps the reservation.

Existing coverage in `src/client/pool/lease_cancellation_tests.rs`:

- `cancelled_checked_out_call_allows_same_lease_to_progress` (cancelled `call`,
  same lease; at the inspected base this ran only at
  `max_in_flight_per_socket(2)` and only followed with another `call`);
- `cancelled_checked_out_call_allows_second_lease_to_progress` (cancelled
  `call`, a second lease on the same slot);
- `checkout_cancellation_without_pending_response_releases_protocol_permit`
  (checkout blocked on the physical socket, cancelled, gate asserted back).

Coverage in `src/client/pool/lease_tests.rs`:
`checkout_cancellation_keeps_pending_protocol_reservation` proves the
complementary case — a blocked checkout cancelled while a reply is pending
keeps the permit.

The uncovered shapes this plan adds are a cancelled split-phase `send` on the
retained lease, and the issue's first reproduction at
`max_in_flight_per_socket(1)`.

## Conformance basis

- ADR 013,
  `docs/adrs/adr-0013-single-owner-client-pool-scheduler-and-slot-graph.md`,
  accepted text plus the 2026-12-05 addendum recording the #827 fix.
- `docs/wireframe-client-design.md`, "Decision record for 17.2.1" (the lease's
  protocol-gate and cancellation behaviour).
- `docs/developers-guide.md`, "App inbound and outbound helper boundaries"
  (each slot's protocol gate and the cancellation guards).
- `docs/users-guide.md`, "Client pools" (interrupted work discards the socket).
- Issue [#943](https://github.com/leynos/wireframe/issues/943) and the
  original-issue assessment it requires.

Requirements derived from those sources:

- `REQ-gate-release`: a cancelled operation that leaves no reply pending
  releases the slot's protocol gate.
- `REQ-retained-progress`: the same lease can run another operation after
  cancellation without waiting on the gate it holds.
- `REQ-pending-kept`: a blocked checkout cancelled while a split-phase reply is
  pending keeps the reservation.
- `REQ-socket-discard`: the cancelled socket is discarded and is not reused.

Gaps to close: `GAP-send-cancel` (no test cancels a `send`) and
`GAP-single-flight` (no retained-lease test at `max_in_flight_per_socket(1)`).

Trace:

```plaintext
REQ-gate-release      -> EP-M1 -> cancelled_checked_out_call_allows_same_lease_to_progress
REQ-retained-progress -> EP-M1 -> cancelled_checked_out_call_allows_same_lease_to_progress
REQ-pending-kept      -> EP-M1 -> checkout_cancellation_keeps_pending_protocol_reservation
REQ-socket-discard    -> EP-M1 -> assert_replacement_socket in every row
GAP-send-cancel       -> EP-M1 -> split_phase_send row
GAP-single-flight     -> EP-M1 -> max_in_flight_per_socket(1) in the shared builder
```

## Verification plan

### Abstract model

State per lease: `pending_responses ∈ ℕ`, `permit ∈ {None, Some}`, and the
slot's `gate ∈ {free, held}`. Invariant outside an operation:
`permit.is_some() ⟺ pending_responses > 0`. An operation either completes
(pending count updated, permit released unless positive) or is cancelled
(connection dropped first, clearing the count; guard then releases the permit
because the count is zero).

### Invariants and lemmas

- `INV-gate`: outside an operation, the lease holds the gate only while it owns
  an unread reply. Establishes `REQ-gate-release`.
- `INV-progress`: a subsequent operation on the same lease completes within
  `GRACE`. Establishes `REQ-retained-progress`.
- `L-cancel-order`: the armed `SlotConnection` drop precedes the permit guard
  drop, so the count is already zero when the guard inspects it. This is the
  lemma that makes `INV-gate` hold on the cancellation path, and its evidence
  is the positive test plus the negative control.
- `INV-reservation`: a cancellation while a reply is pending keeps both the
  socket and the gate. Preserves `REQ-pending-kept`.

### Axioms (trusted, not verified here)

- `AXIOM-tokio`: dropping an unfinished future runs its locals' destructors in
  reverse declaration order.
- `AXIOM-bb8`: a `bb8` checkout blocked on a size-one pool resolves when the
  held connection is dropped.
- `AXIOM-fixture`: `PoolTestServer` with `LateFirstResponse` signals request
  receipt before writing the held reply.

### Methods per obligation

- Obligation: `INV-gate`, `INV-progress` for a cancelled `call` followed by
  either a `call` or a split-phase `send` on the retained lease at
  `max_in_flight_per_socket(1)`. Method: parameterized `rstest` over a `Copy`
  operation selector. Rationale: two rows that exercise different completion
  paths — a whole exchange that releases the gate again, and a send that leaves
  it held — so neither row is a restatement of the other. A selector enum
  avoids the string-heavy ratio trap that duplicated `&str` cases create.
  Domain: `{Call, Send}`. Artefact:
  `cancelled_checked_out_call_allows_same_lease_to_progress` in
  `src/client/pool/lease_cancellation_tests.rs`. Evidence: passes after the
  change; the `call` row times out at the second operation when the guard is
  reverted. Non-vacuity: the fixture's delivery signal fires only after the
  request reaches the server, so the cancellation provably happens with the
  connection checked out; the `assert_replacement_socket` call then requires
  `connection_count() == 2`, proving the socket was discarded rather than
  silently reused.
- Obligation: `INV-reservation` under cancellation.
  Method: existing `checkout_cancellation_keeps_pending_protocol_reservation`.
  Rationale: already exercises the complementary branch and must keep passing;
  no new artefact needed. Evidence:
  `cargo test --lib --all-features client::pool::lease::tests` remains green.
  Non-vacuity: the test asserts `available_protocol_permits() == 0` while the
  reply is pending, so the reservation claim is observable.

### Formal verification decision

No model checking or proof is needed. The property is a single-lease counting
invariant over two states, already exercised by deterministic current-thread
tests; a Loom model of the client pool remains the deferred work recorded in
ADR 013.

### Suggested BDD features

The `client_pool.feature` scenario "Client pool recovers a retained lease after
cancellation" already covers the user-visible outcome. No new scenario is
proposed.

## Plan of work

### `EP-M1` coverage for the uncovered shapes

Add a `FollowUpOperation` `Copy` enum and parameterize the existing same-lease
regression in `src/client/pool/lease_cancellation_tests.rs` over it. The pool
builder takes `max_in_flight`, and this test now uses the issue's single-flight
value of 1 rather than the previous 2.

Each row acquires a single lease, starts a whole-request `call` against
`PoolServerBehavior::LateFirstResponse`, waits for the fixture's delivery
signal, cancels by leaving the scope, releases the delayed reply, then runs the
selected follow-up operation on the same lease under `GRACE` and asserts the
server accepted two physical connections.

### `EP-M2` negative control

The fix has two halves: the guard that releases the permit, and the
`admit_operation` clause that reuses a stored permit. Reverting only the guard
does **not** reproduce the report, because the reuse clause then hands the
stranded permit straight back to the same lease. Reproduce the original
self-wait by reverting both:

1. make `ProtocolPermitGuard::drop` a no-op, and
2. restore `if !has_pending_response` in `admit_operation`, dropping the
   `&& pending_response_permit.is_none()` reuse condition.

Run the new test, record the timeout, and restore both files with
`git checkout --`. This demonstrates the test detects the defect rather than
passing vacuously.

### `EP-M3` documentation and delivery closure

Record the added coverage in `CHANGELOG.md`, update the ADR 013 addendum to
name the new cases, and confirm the users' guide and developers' guide claims
still match the code. Then run the full gate sequence and publish.

## Concrete steps

```plaintext
Working directory: <worktree root>
Red: cargo test --lib --all-features client::pool::lease
     -> the new rows time out at the second operation with the guard reverted
Green: same command
     -> all lease cancellation cases pass
Local gates: make check-fmt; make lint (rustdoc, Clippy, Whitaker);
             make markdownlint (runs make spelling); make test
Hosted CI:   the build-test job runs make check-fmt, make lint, make test,
             make test-doc, make test-ui, make test-feature-gate and the rest
```

## Validation and acceptance

Acceptance is: `cargo test --lib --all-features client::pool::lease::tests`
passes, the new parameterized case is present for both operation kinds, the
negative control fails for the intended reason, and the full gate sequence
passes for the final head.

## Idempotence and recovery

All steps are test additions and documentation edits; re-running them is safe.
The negative control is the only mutating step and is restored with
`git checkout -- src/client/pool/lease/permit_guard.rs` and the same command for
`src/client/pool/lease/mod.rs`.

## Artefacts and notes

`EP-M1` green run at `d6ad1341`:

```plaintext
running 8 tests
test ...::cancelled_checked_out_call_allows_same_lease_to_progress::case_1_whole_call ... ok
test ...::cancelled_checked_out_call_allows_same_lease_to_progress::case_2_split_phase_send ... ok
test result: ok. 8 passed; 0 failed; 0 ignored; 0 measured; 1771 filtered out; finished in 0.07s
```

`EP-M2` negative control, same command, with both halves of the #827 fix
reverted:

```plaintext
running 2 tests
test ...::cancelled_checked_out_call_allows_same_lease_to_progress::case_1_whole_call ... FAILED
test ...::cancelled_checked_out_call_allows_same_lease_to_progress::case_2_split_phase_send ... FAILED
---- ...::case_2_split_phase_send stdout ----
Error: Timeout(Elapsed(()))
---- ...::case_1_whole_call stdout ----
Error: Timeout(Elapsed(()))
test result: FAILED. 0 passed; 2 failed; 0 ignored; 0 measured; 1777 filtered out
```

The timeout is the exact symptom the issue reports, so the table detects the
defect rather than passing vacuously.

## Interfaces and dependencies

No new interfaces or dependencies. The new test uses `rstest`, `tokio::time`,
and the existing `PoolTestServer` fixture.

## Revision note

- 2026-12-16: Initial draft for verification-only delivery of #943.
- 2026-12-16: Marked `EP-M1` and `EP-M2` complete with the focused green run and
  the negative-control timeout transcript, filled in
  `Outcomes & retrospective`, and set the status to complete. Addressed
  CodeRabbit's Developer Documentation pre-merge finding, which read the earlier
  `IN PROGRESS` draft.
- 2026-12-16: Ticked every remaining progress item, including `EP-M3`, once
  `check-fmt`, lint (rustdoc, Clippy, Whitaker), `markdownlint` (which runs
  `spelling`) passed and the focused and hosted `build-test` suites were green.
  Corrected the conformance-basis citations to the real section headings and
  dropped `make nixie` from the gate list, since a plan without Mermaid
  diagrams has nothing for it to check. Progress and the revision note now
  agree on `EP-M3`.
