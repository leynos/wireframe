# Align Tokio task boundaries with ownership boundaries (#635)

This ExecPlan is a living document. Keep the Progress, Surprises, and Decision
Log sections current as work proceeds so another agent can continue after a
context compaction.

## Purpose

Epic [#635](https://github.com/leynos/wireframe/issues/635) proposes that
Wireframe's runtime ownership graph match its task topology: one deliberate
shared root per independently owned object graph, ordinary borrowing inside a
task, single-owner actors for mutable coordination state, and no spawned task
that exists only to satisfy an artificial `'static` boundary.

Every implementation slice named by the epic has landed on `main`:

- [#636](https://github.com/leynos/wireframe/issues/636),
  [#637](https://github.com/leynos/wireframe/issues/637), and
  [#638](https://github.com/leynos/wireframe/issues/638) proposed the records;
- [#639](https://github.com/leynos/wireframe/issues/639) established the
  baselines;
- [#640](https://github.com/leynos/wireframe/issues/640) removed the local
  hot-path taxes;
- [#641](https://github.com/leynos/wireframe/issues/641),
  [#642](https://github.com/leynos/wireframe/issues/642), [#643](https://github.com/leynos/wireframe/issues/643),
  and [#644](https://github.com/leynos/wireframe/issues/644) introduced the
  prepared application and the connection-local runtime;
- [#645](https://github.com/leynos/wireframe/issues/645),
  [#646](https://github.com/leynos/wireframe/issues/646), and
  [#647](https://github.com/leynos/wireframe/issues/647) rebuilt the client
  pool around one scheduler owner;
- [#648](https://github.com/leynos/wireframe/issues/648) collapsed the nested
  application-owned sharing; and
- [#649](https://github.com/leynos/wireframe/issues/649) published ADRs 011,
  012, and 013 and the review guidance.

This plan therefore scopes the remaining work to *closing* the epic: verify the
landed contracts against the current tree, correct any statement that has
drifted from the code, and record the outcome. It is deliberately not a second
implementation pass.

## Base and branch

- Branch: `issue-635-epic-align-tokio-task-boundaries-with-ownership-boundaries`
- Base: `main` at `a92ddf37`.

## Progress

- [x] Renamed the session branch and set the Lody session title.
- [x] Commented the Lody session link on the epic.
- [x] Confirmed every sub-issue of the epic is closed and every named ADR is an
      accepted record under `docs/adrs/`.
- [x] Verified the hot-path contracts in source: the actor awaits
      `CancellationToken::cancelled()` on a borrowed token; the connection-local
      `Fragmenter` is stored by value; the `FnService` callback is stored by
      value; no push send path clones a sender.
- [x] Verified the prepared-application contracts: one `Arc<PreparedApp>`,
      prepared before readiness, shared across connection tasks; one protocol
      owner per connection through `ProtocolDispatch`.
- [x] Verified the pool contracts: one `Arc<PoolCore>` rooting
      `Box<[PoolSlot]>`,
      no per-slot `Arc`, waiter state owned by the scheduler task with no mutex,
      exactly one scheduler spawn per pool.
- [x] Corrected ADR 011's R3 evidence and the historical Context bullet that
      still described a full-queue sender clone.
- [x] Confirmed the runtime-ownership baselines need no edit: their statement
      about the full-queue clone is scoped to the #756 capture, which predates
      #640, so it is correct as history.
- [x] Run the deterministic count witnesses in
      `tests/runtime_ownership_benchmark_helpers/`: 37 tests pass, both in CI's
      `build-test` job and in a local run.
- [x] Hosted CI green on the first published head: `build-test`, `package`,
      MSRV, CodeQL, CodeScene, and the three CodeQL `Analyze` jobs all pass.
- [x] CodeRabbit reviewed the first head and raised two minor findings, both
      about branch conditions this addendum had flattened. Both are fixed in
      0f06d14c and answered in their threads.
- [ ] Obtain a review covering the fixed head. CodeRabbit auto-paused after the
      checkpoint commits, so a `resume` is queued as `66085f7b`.
- [x] Decided against a fresh benchmark capture: the host was carrying a load
      average of 60-160 on 24 threads against the baselines' recorded ~16, so a
      new capture would add a confound rather than evidence.

## Decision log

- **Correct in an addendum, not in place.** ADR 011 is an accepted record. Its
  decision text stays byte-identical, and the correction is a dated addendum
  that names the two superseded statements. This preserves the history of what
  was decided and when.
- **Do not edit the baselines' capture commentary.** Its sentence about the
  full-queue clone describes the tree the #756 corrected capture measured. #640
  removed that clone afterwards, so the sentence is correct for its date.
  Editing it would falsify a dated measurement record.
- **Do not re-run the timing capture as evidence of improvement.** The host is
  shared and was carrying a load average far above the baselines' recorded ~16
  on 24 threads during this work. The epic's evidence obligation is already met
  by the captures of 2026-11-26, 2026-12-04, and 2026-12-06; a new capture
  under this load would add a confound, not evidence.
- **Rely on the exact counts for regression.** Factory calls, middleware
  transforms, scheduler spawns, and live-task deltas are integers, and the
  suite asserts them. They are the agreement this epic's Definition of Done
  asks for, and they do not vary with machine load.

## Surprises

- ADR 011's R3 row claimed `PushHandle` "clones the sender only when the queue
  is full". That was already inaccurate when the row was published: #640 had
  removed the clone, and #875 later reorganized the code into
  `src/push/queues/handle/lane.rs`. The current full-queue path polls
  `sender.reserve()` through a borrowed `&mpsc::Sender`.
- The baselines' matching sentence is *not* stale, because it is scoped to a
  capture taken before #640. Two documents described the same clone, and only
  one had drifted.
- `src/connection/mod.rs` documents one deliberate per-connection handle clone
  for setup, which is a task-boundary hand-off rather than a per-iteration cost.

## Validation strategy

- Documentation gates: `make check-fmt`, `make markdownlint`, and `make nixie`.
  `make markdownlint` runs the spelling gate, which requires Oxford `-ize`
  spellings.
- Deterministic witnesses:
  `cargo test --test runtime_ownership_benchmark_helpers --features test-support,pool`.
  These assert the exact counts and the zero-spawn acquisition contract.
- Full commit gates before the milestone commit, run through the repository's
  normal targets.
