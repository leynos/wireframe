# Adopt abort-and-join server task ownership in the remaining async test harnesses (#942)

## Goal

`ServerTaskGuard` (added for #651) owns a spawned server task and reaps it on
every exit path, but it had not been adopted everywhere. Helpers, fixtures and
tests still owned `JoinHandle`s directly, so a connection error or a callback
panic could leave a spawned server task unowned, or abort it without awaiting.

This change moves every remaining async test helper, fixture and server-side
test onto the guard, so:

- no helper leaves a spawned server task unowned after a connection error or a
  callback panic;
- every aborted server handle is awaited; and
- server errors remain visible to the tests that need them.

## Constraints

- Preserve feature gates (`not(loom)`, `test-support`, `pool`), fixture
  behaviour, and error precedence.
- Do not wrap a consuming join future in `tokio::time::timeout`: that drops the
  guard and stops the task without observing it. The bound belongs on the guard.
- Keep tests deterministic with synchronization signals and bounded waits; do
  not rely on sleeps to prove cleanup.

## Approach

### 1. Extend the guard with a bounded join

`ServerTaskGuard::join_within(bound)` is `join` with an upper bound. It returns
`JoinOutcome::{Finished, Failed, TimedOut}`, and the expired path aborts and
awaits the task before reporting the timeout. This replaces the two duplicated
`timeout(&mut connection)` blocks in
`tests/common/server_streaming_scenario.rs` and
`tests/server_terminator_observation.rs`, which previously owned a bare
`JoinHandle` and aborted-then-awaited by hand.

`JoinOutcome` is re-exported beside `ServerTaskGuard` in
`src/test_helpers/mod.rs`.

### 2. Streaming `TestServer` guards

- `src/client/tests/streaming_infra.rs`: `TestServer` wraps
  `ServerTaskGuard<()>`. Guarded runners retain the server through client work
  and reap it before returning, including body errors and panics.
- `src/client/tests/send_streaming_infra.rs`: `ReceivingServer` wraps
  `ServerTaskGuard<Vec<Vec<u8>>>`. Its guarded runner owns the client work and
  assertions, then joins the server and returns the collected frames.
- Every `send_streaming*`, `fragmentation`, `frame_hooks_stream`,
  `unsolicited*`, `streaming`, `streaming_parity` and `streaming_terminator`
  site was moved onto these helpers so the client and its assertions run under
  the guard.

### 3. BDD fixtures

Each world now stores `ServerTaskGuard<T>` rather than `JoinHandle<T>`, and its
`Drop` stops and awaits the task on the world's own runtime (the outcome is
discarded, because `Drop` cannot report it). Where a step can still return an
error, an `abort_server`/`finish_server` step propagates a panicked server.

- `tests/fixtures/client_send_streaming.rs`
- `tests/fixtures/client_streaming/{mod,modes}.rs`
- `tests/fixtures/client_request_hooks.rs`
- `tests/fixtures/panic.rs` (a bounded `join_within` over the shutdown drain)
- `tests/fixtures/codec_stateful.rs`
- `tests/fixtures/client_lifecycle.rs`
- `tests/fixtures/client_preamble/mod.rs`

### 4. Integration tests

- `tests/client_runtime.rs`: finite echo and error-path servers run their
  connect and assertions inside a guarded body. Successful bodies require
  completion through `run_and_join_within` under a two-second bound. Errors and
  panics abort and await the server before propagating.
- `src/client/tests/tracing.rs`: the three remaining handlers run inside
  `run_and_join`.
- `tests/server.rs`, `tests/server_lifecycle_model.rs`,
  `tests/server_lifecycle_observability.rs`,
  `tests/server_terminator_observation.rs`: supervisor handles move into the
  guard; `abort_and_join` distinguishes a cancelled supervisor (`None`) from
  one that completed (`Some(())`).
- `tests/client_preamble/{basic,greetings,rejection,timeouts}.rs` and
  `tests/client_preamble/support.rs`: the preamble server becomes a guarded
  task; `abort_and_join` replaces bare `abort` in the parked cases.
- `tests/client_lifecycle.rs`: the three lifecycle tests run inside
  `run_and_join` and propagate both the body and the server result.

### 4a. Abort-without-await sites found in the acceptance sweep

Sweeping every `tokio::spawn` in `src/client/tests`, `tests/`, and
`wireframe_testing/src` against the acceptance criteria turned up four more
places where a spawned task was aborted and never awaited:

- `tests/fixtures/client_fragmentation_assembly.rs`: `RawServer` owned a bare
  `JoinHandle` and its `Drop` only aborted it. The handle is now a
  `ServerTaskGuard`, `collect_server_frames` joins it, and the world's `Drop`
  aborts and awaits it on the world's own runtime.
- `tests/fixtures/client_frame_codec.rs`: the recording peer was aborted in
  `Drop` without being awaited. It is now guarded, `stream_body` joins it, and
  `Drop` aborts and awaits it on the fixture runtime.
- `tests/message_assembly_config.rs`: the connection task was aborted and left
  detached. It is now guarded and the scenario aborts and awaits it.
- `tests/connection/response_completion.rs`: `stop_actor` aborted the actor and
  returned. Attribution note: this is an actor task, not a server task, so it
  is outside the issue's wording; it is included because the acceptance
  criterion "every aborted handle is awaited" applies to the harness as a whole.

`tests/client_multiplex/support.rs` also aborts its driver in `Drop` without
awaiting. That is a client-multiplex driver rather than a spawned server, and
`Drop` on a `Session` has no runtime in scope, so it keeps the abort-only
fallback.

### 5. `WireframePair`

`WireframePair` owns a `RunningWireframeServer`, not a spawned `JoinHandle`, so
there is no detached task to leak; the bounded drop cleanup the issue named is
already gone after the harness delegation. The only spawned task — startup —
keeps its bespoke `AbortOnDrop`: `wireframe_testing` builds against `wireframe`
without `test-support`, so `ServerTaskGuard` is not compiled there (see the
feature-boundary lesson below). That guard aborts the task when the awaiting
future is cancelled, and the task is awaited on the success path, so a
cancelled startup never detaches a task that still owns the listener.

### 6. Documentation

`docs/developers-guide.md`, "The server-task cleanup contract", records the new
`join_within` bound rule and the completed migration list.

## Progress

- [x] Guard `join_within` + `JoinOutcome`, with behavioural tests.
- [x] Streaming `TestServer` and `ReceivingServer` guards and all their call
      sites.
- [x] BDD fixtures and their step definitions.
- [x] Sample-server and tracing tests.
- [x] Server-side lifecycle and terminator-observation tests.
- [x] Preamble and lifecycle integration tests.
- [x] `WireframePair` startup guard; developer-guide update.
- [x] Acceptance sweep: `client_fragmentation_assembly`, `client_frame_codec`,
      `message_assembly_config`, and `response_completion` now await the
      handles they abort.
- [x] `cargo check --workspace --all-targets` clean (zero errors, zero
      warnings); `make check-fmt` clean.
- [x] `cargo clippy --workspace --all-targets --all-features -- -D warnings`
      clean (zero findings), after fixing the `shadow_reuse`,
      `excessive_nesting`, `let_unit_value`, `dropping_copy_types`, and
      `E0283` findings the refactor introduced.
- [x] Full `make lint` chain clean after the splits: `lint-doc`,
      `lint-clippy`, `lint-whitaker`, `lint-python-docs`, `yamllint`,
      `actionlint`.
- [x] `make test` clean: 3756 tests across 138 suites, zero failures.
- [x] Draft PR opened; CodeRabbit review run and its two documentation
      findings fixed (Oxford spelling, and a startup-ownership account that
      contradicted the feature-boundary lesson).
- [x] CodeRabbit's original-issue assessment (Assessment-ID
      `issue942-original-20261217-a`) returned "incomplete" with eight findings;
      all eight are repaired. See "Assessment round two" below.
- [x] Full `make typecheck`, `make check-fmt`, `make lint`, `make test`,
      `make markdownlint` and `make nixie` chain clean on the repaired tree
      (run 26: `make test` exit 0 after 2105 s, every target and all 74
      trybuild fixtures green).
- [x] Merged `origin/main` and guarded the newly added harnesses: the
      inactivity connection fixture, the typed preamble lifecycle support, the
      graceful-close task, the inbound-handler watch scenarios and parked-gauge
      scenarios, and the server-runtime unit tests.
- [x] Full `make typecheck`, `make check-fmt`, `make lint`, `make test`,
      `make markdownlint` and `make nixie` chain clean on the merged tree
      (`make test` exit 0 across 140 test binaries).
- [x] CodeRabbit's original-issue reassessment (Assessment-ID
      `issue942-original-20261218-b`) returned "not yet clear" with four
      findings; all four are repaired. See "Assessment round three" below.
- [x] Full `make typecheck`, `make check-fmt`, `make lint`, `make test`,
      `make markdownlint` and `make nixie` chain clean on the round-three tree
      (all six targets exit 0).
- [x] Refreshed `wireframe_testing/tests/ui/loom_non_loom_exports.stderr` for
      the re-exported `JoinOutcome`, repairing the `build-test` compile-time
      API check.
- [x] Made `pool_builders`' `futures::FutureExt` import unconditional so the
      standalone feature-gate consumer compiles without `testkit`;
      `make test-feature-gate` and `make test-pool-no-metrics` pass.
- [x] Full `make typecheck`, `make check-fmt`, `make lint`, `make test`,
      `make markdownlint` and `make nixie` chain clean on the feature-gate
      repair tree (all six targets exit 0).
- [x] CodeRabbit's original-issue reassessment (Assessment-ID
      `issue942-original-20261220-d`) returned "not yet clear" with three
      findings; all three are repaired. See "Assessment round four" below.
- [x] Full eight-target sequential chain clean on the round-four tree:
      `make typecheck`, `make check-fmt`, `make lint`, `make test`,
      `make markdownlint`, `make nixie`, `make test-feature-gate` and
      `make test-pool-no-metrics` all exit 0, with every trybuild fixture
      green.
- [x] CodeRabbit's original-issue reassessment (Assessment-ID
      `issue942-original-20261220-e`) returned "not yet clear" with three
      findings; all three are repaired. See "Assessment round five" below.
- [x] Reconciled the saved CodeRabbit pre-merge rows: added discriminating
      pool-builder failure and scenario-wrapper tests, named the missing
      test-helper APIs in the developers' guide, and added trybuild fixtures
      for `JoinOutcome`'s `must_use` diagnostic. See "Pre-merge reconciliation"
      below.
- [x] Full eight-target sequential chain clean on the final round-five and
      pre-merge tree: `make typecheck`, `make check-fmt`, `make lint`,
      `make test`, `make markdownlint`, `make nixie`,
      `make test-feature-gate` and `make test-pool-no-metrics` all exit 0
      (`make test` took 2034 s with all 140 test binaries and every trybuild
      fixture green).
- [x] CodeRabbit's original-issue reassessment (request Assessment-ID
      `issue942-original-20261220-f`) returned "not yet clear" with two
      findings; both are repaired. See "Assessment round six" below.
- [x] Full eight-target sequential chain clean on the round-six tree:
      `make typecheck`, `make check-fmt`, `make lint`, `make test`,
      `make markdownlint`, `make nixie`, `make test-feature-gate` and
      `make test-pool-no-metrics` all exit 0 (`make test` reports 140
      `test result: ok` and zero failures, including all trybuild fixtures).
- [x] CodeRabbit's original-issue reassessment (request Assessment-ID
      `issue942-original-20261220-g`) returned "not yet clear" with two
      findings and a BDD runtime-restoration coverage note; both findings are
      repaired and the regression coverage is added. See "Assessment round
      seven" below.
- [x] Full eight-target sequential chain clean on the round-seven tree:
      `make typecheck`, `make check-fmt`, `make lint`, `make test`,
      `make markdownlint`, `make nixie`, `make test-feature-gate` and
      `make test-pool-no-metrics` all exit 0 (`make test` reports 140
      `test result: ok` and zero failures, including all trybuild fixtures).
- [x] CodeRabbit's original-issue reassessment (request Assessment-ID
      `issue942-original-20261220-h`) returned "not yet clear" with two findings
      and a BDD cleanup-unwinding coverage gap; both findings are repaired and
      the cleanup regression is added. See "Assessment round eight" below.
- [x] Full eight-target sequential chain clean on the round-eight tree:
      `make typecheck`, `make check-fmt`, `make lint`, `make test`,
      `make markdownlint`, `make nixie`, `make test-feature-gate` and
      `make test-pool-no-metrics` all exit 0 (`make test` reports 140
      `test result: ok` lines and zero failures, including all trybuild
      fixtures).

## Assessment round two

CodeRabbit's original-issue assessment (Assessment-ID
`issue942-original-20261217-a`) judged the PR incomplete. Each finding and its
repair:

1. **Pool tasks.** `run_pool_test_accept_loop` now owns its connections in a
   `JoinSet`, reaps finished ones as it runs, and aborts and awaits the rest
   when the accept loop ends.
2. **Pair connector panic.** `connect_ready` catches a panicking connector,
   drains the server, then resumes the payload.
3. **Streaming assertions.** `server_streaming_scenario` gains `run_guarded`,
   and the half-close and terminator tests now run setup, reads and assertions
   under it.
4. **BDD runtime restore.** `block_on` in the send-streaming, streaming and
   fragmentation-assembly worlds restores the runtime before resuming a panic.
5. **Server replacement.** The lifecycle, preamble and panic fixtures reap the
   previous guard before installing a replacement.
6. **Wider audit.** `client_fragmentation_assembly/support.rs`,
   `server_streaming_backpressure_idle`, `message_assembly_concurrency_cap`,
   `prepared_app/tcp` and `fixtures/client_runtime` now guard their tasks. The
   client frame-codec tests use a guarded `ByteSink` helper
   (`tests/common/byte_sink.rs`) so a failed exchange aborts and awaits the
   recording peer. The slow-I/O fixture reaps a completed drive before starting
   a replacement, and the generated shutdown test aborts and awaits its drain
   observers when its deadline expires. `build_preamble_pool` and the benchmark
   pool harness shut their server down when construction or warm-up fails, and
   the in-flight harness guards its releasing task.
7. **Panic fixture.** The guard is created before the readiness wait and the
   task returns the serve loop's result, so a server error is no longer
   swallowed.
8. **Documentation.** The developers' guide now says migrated harnesses *should*
   follow the contract and lists what has been migrated.

## Assessment round three

CodeRabbit's original-issue reassessment (Assessment-ID
`issue942-original-20261218-b`) still judged the PR incomplete. Each finding
and its repair:

1. **Inactivity harness bodies.** `Connection` in
   `tests/common/inactivity_support.rs` now exposes `ConnectionPeer` and
   `run`/`run_within`, which drive the entire fallible setup, reads and
   assertions inside the guarded server join. The TCP fixture also catches
   unwinds, stops the listener on every exit, and resumes the payload after
   cleanup.
2. **Watch and parked-gauge reaping.** The inbound-handler `Scenario` helpers
   gained guarded `run_within`/`run_and_abort` bodies and an unwind-safe
   `run_setup`, so failed setup or assertions abort and await the connection.
   `Sentinel` is reaped on every exit, and `Paired::run` settles each ending
   through the shared `settle_outcome` helper. Guarded bodies use `AsyncFnOnce`
   closures so edition-2024 async closures type-check.
3. **Prepared-frame construction.** `tests/prepared_app/tcp.rs` builds the
   frame before binding and spawning the server, leaving only the guarded
   exchange and dispatch after the spawn.
4. **Pair panic oracles.** The client-configuration panic test in
   `wireframe_testing/src/client_pair_panic_tests.rs` and the connector panic
   test in `wireframe_testing/src/server_harness/connector_panic_tests.rs` hold
   a request in flight, poll the caught attempt to prove cleanup remains
   pending, release both handler and peer, then assert one teardown completed
   before the panic resumes. Both oracle tests also release and await the held
   attempt when a polling assertion fails, and the connector setup shuts down
   its handle if peer setup fails. The panic connector test moved to its own
   child module and the configuration panic helpers to a `#[path]` child module
   so each file stays under 400 lines.
5. **CodeScene.** Decomposed the changed helpers into small named functions;
   every changed file now scores 10.00 locally.

## Assessment round four

CodeRabbit's original-issue reassessment (Assessment-ID
`issue942-original-20261220-d`) judged the PR not yet clear. Each finding and
its repair:

1. **Parked-pair gauge waits.** In
   `src/app/inbound_handler/stream_parked_gauge_scenarios.rs` the fallible
   `await_gauge(&snapshotter, 3.0)` call and its `parked=3` progress line now
   sit inside each `Paired::run` body. No fallible work runs between
   `parked_pair` returning and `Paired::run` taking ownership of the connection
   guard, so a gauge failure or panic is settled by `Paired::run` itself.
2. **Backpressure connection guard.** In
   `tests/server_streaming_backpressure_idle.rs`, `drain_after_backpressure`
   now borrows the connection slot and leaves the guard there until the reads
   and producer-send wait have finished. Any failure or panic in those steps
   reaches the outer unwind-safe handler with the guard still in the slot, so
   it is aborted and awaited; only the final join takes the guard and preserves
   `finish_idle_connection`'s error reporting.
3. **Configuration-panic drain ordering.** In
   `wireframe_testing/src/client_pair_panic_tests.rs`, the connection teardown
   callback now signals entry and waits on a separate teardown release gate.
   The test confirms the caught configuration attempt remains pending while
   that gate is held, releases it, and samples the teardown count before
   awaiting the client task. `wait_until_panicking` now has a `STEP_TIMEOUT`
   deadline so a startup stall fails instead of hanging. Errors and panics from
   the held probes are settled after the teardown gate is released and the
   attempt and client task have been awaited.

The full sequential gate chain on this tree passed: `make typecheck`,
`make check-fmt`, `make lint`, `make test`, `make markdownlint`, `make nixie`,
`make test-feature-gate` and `make test-pool-no-metrics` each exited 0. The
targeted client-pair, parked-gauge and backpressure regressions also passed.

## Assessment round five

CodeRabbit's original-issue reassessment (Assessment-ID
`issue942-original-20261220-e`) judged the PR not yet clear. Each finding and
its repair:

1. **Streaming setup cleanup.** The fallible
   `setup_streaming_test` helper, which returned a live server guard before
   connecting, is replaced by `run_scripted_stream` and
   `TestServer::run_with_client`. Connection setup now runs inside the guarded
   future, so a failed connection aborts and awaits the server instead of
   falling back to the guard's abort-only `Drop`.
2. **Complete guarded bodies.** Every streaming and unsolicited caller now
   drives its client setup, reads, assertions and error propagation inside
   `TestServer::run` or `run_with_client`. `collect_typed_items` and the
   remaining helpers join on success as well as on error or panic, including
   the tracing and unsolicited-metrics tests.
3. **Synchronous callback panics.** `TestServer::run` and
   `ReceivingServer::run_guarded` invoke their callback inside the guarded
   future, so a panic while constructing the callback's future is caught by
   `run_and_join` before the server is aborted and awaited. Regression tests in
   `streaming_infra_tests.rs` and `send_streaming_infra_tests.rs` prove the
   server is reaped before the panic resumes.

## Pre-merge reconciliation

CodeRabbit's saved pre-merge table reported one failed and two warning rows
from an earlier head. Each row and its disposition on this branch:

1. **Testing (Overall).** The two panic-drain oracles now hold an in-flight
   connection, assert that the caught operation stays pending until the held
   teardown completes, and require one teardown before the panic resumes. New
   tests in `src/test_helpers/pool_builders_tests.rs` cover a failing
   `build_preamble_pool` builder and the success, error, and panic paths of
   `run_pool_server_scenario`. Each test probes the listener with a synchronous
   `connect_timeout`, so a server stopped only by the guard's abort-on-drop
   fallback still accepts the probe and fails the test.
2. **Developer Documentation.** `docs/developers-guide.md` now names
   `run_and_join_within(bound, body)` beside `run_and_join` and
   `run_and_abort`, names `run_pool_server_scenario` in the `PoolTestServer`
   paragraph, and lists the guarded `ByteSink` peer in the migration list.
3. **Testing (Compile-Time / Ui).** `tests/ui/join_outcome_is_must_use.rs`
   compiles fail when the `JoinOutcome` returned by `join_within` is discarded,
   and `tests/ui/join_outcome_is_handled.rs` handles the outcome without a
   warning; both are registered in `tests/compile_error.rs`.

## Assessment round six

CodeRabbit's original-issue reassessment (request Assessment-ID
`issue942-original-20261220-f`) judged the PR not yet clear. Each finding and
its repair:

1. **Connection actor cleanup.** `tests/connection/response_completion.rs` now
   moves the spawned actor handle into `ServerTaskGuard` immediately after
   spawn. The whole test body (completion wait, drop check, follow-up write,
   liveness assertion and cancellation) runs under the guard; `settle_actor`
   joins within `HOOK_WAIT` on success and aborts and awaits on a body error or
   panic before propagating, preserving the actor result and bounded shutdown.
2. **Multiplex scripted peers.** `tests/client_multiplex/support.rs` adds
   `spawn_peer`, `run_with_peer`, `start_with_peer` and `run_peer_scenario`.
   Peers are guarded from spawn, scenario bodies run under
   `run_and_join_within(CALL_TIMEOUT, ...)`, and peer I/O errors, task failures
   and bounded-join timeouts remain visible. The fixture and integration tests
   now share these helpers.

## Assessment round seven

CodeRabbit's original-issue reassessment (request Assessment-ID
`issue942-original-20261220-g`) judged the PR not yet clear. The two findings
and the verification note:

1. **Preamble accept task.** `src/client/tests/preamble_exchange.rs` now wraps
   the accept task in `ServerTaskGuard` immediately after spawn and runs
   `TcpStream::connect` inside `run_and_join`, so a connection error aborts and
   awaits the accept task and accept I/O errors remain visible.
2. **Unsolicited burst peer.** `src/client/tests/unsolicited_stream_burst.rs`
   now returns `io::Result` from the burst writer, wraps it in
   `ServerTaskGuard` from spawn, and runs the client body under `run_and_join`.
   A body error or panic aborts and awaits the peer, and the peer's I/O or join
   error is preserved.
3. **BDD runtime restoration coverage.**
   `tests/fixtures/runtime_restore_tests.rs` exercises the send-streaming,
   streaming and fragmentation-assembly worlds' `block_on` after a panic,
   asserting each restores its runtime before resuming so the world remains
   usable.

The affected preamble, burst and runtime-restoration regressions passed, as did
the full eight-target sequential gate chain on the repaired tree.

## Assessment round eight

CodeRabbit's original-issue reassessment (request Assessment-ID
`issue942-original-20261220-h`) judged the PR not yet clear. The two findings
and the cleanup-coverage gap:

1. **Connection actor fairness test.** `tests/connection_actor_fairness.rs` now
   moves the spawned actor into `ServerTaskGuard` immediately after spawn and
   runs the time-sliced pushes and virtual-clock advances under `run_and_join`.
   The actor's run error and output are preserved and returned only after the
   task has been joined; a body error or panic aborts and awaits the actor. The
   direct fairness tests share `run_fair_actor` so the touched file keeps a
   10.00 CodeScene score.
2. **Standalone feature-gate graceful server.**
   `tests/feature_gate/src/cancellation_reason_field_type.rs` retains the
   spawned server handle through readiness, shutdown and the bounded join
   without depending on `test-support`. A timeout aborts and awaits the server,
   an early error or panic aborts and awaits the pending handle before
   propagating, and server join errors stay visible. The standalone
   feature-gate consumer keeps its feature-off configuration.
3. **BDD cleanup during unwind.** `tests/fixtures/runtime_restore_tests.rs`
   installs a slow-cancelling probe task in the send-streaming, streaming and
   fragmentation worlds, panics inside `block_on`, and asserts the elapsed
   teardown covers cancellation before the outer panic catcher returns. The
   worlds' test-only fields are `pub(super)` so the sibling regression module
   can install the probe; `tests/fixtures/teardown_probe.rs` provides a generic
   typed slow-cancel task. `ClientStreamingWorld` shares one mapped-stream
   collector so the touched fixture keeps a 10.00 CodeScene score.

The targeted fairness, streaming BDD, runtime and cleanup, and feature-gate
regressions passed, as did the full eight-target sequential gate chain on the
repaired tree.

## Assessment round nine

The assessment of head `2ec0546c` identified pooled-call ownership gaps and a
weak teardown assertion. The pooled cancellation helper now retains the handle
through its timeout and awaits termination before returning the timeout error.
Readiness errors and panics also cancel and reap the call. Regression cases
cover successful readiness, readiness errors, readiness panics and slow
cancellation that exceeds the bound.

The BDD unwind regression now checks a destructor-completion channel
immediately after the panic catcher returns, with the probe runtime still
alive. Setup time cannot satisfy this assertion. The streaming approach above
now reflects the guarded runners that replaced the earlier two-phase methods.

The original-issue assessment also found that the codec-recovery runner
connected before entering its cleanup boundary. Connection establishment now
runs inside that boundary, and a connection-refusal regression checks the
server future's destructor signal before accepting the returned error.

All eight sequential gates listed in round eight passed on this repair.

## Assessment round ten

The plan assessment of head `5d9651a7` identified callbacks invoked before
their unwind-catching futures started. Ordinary future-returning closures can
panic while constructing those futures. The pool scenario wrapper, raw
fragmentation server, streaming pair, connection-view servers, fallback route,
streaming request server and guarded exchange now invoke callbacks inside the
caught async block. The equivalent producer runner, parked-gauge sentinel,
stream-watch connection and byte sink runners receive the same correction. Body
errors and panic payloads retain their existing precedence.

The pool scenario panic regression now covers both future construction and
future polling. It probes listener closure synchronously on the current-thread
runtime after catching the panic, so queued abort-only work cannot satisfy it.
The audit found no remaining `AssertUnwindSafe(body(...))` calls or direct
`run_and_abort(body(...))` calls. Named async functions and already-constructed
futures do not have the ordinary callback-construction gap.

The eight gates passed with single-threaded test execution after a parallel
lifecycle scenario connected to a just-released address. Both the BDD and full
suites passed with `RUST_TEST_THREADS=1`. Port reuse remains unconfirmed.

### Stream-watch duplication repair

Hosted CodeScene flagged the two stream-watch runners' repeated ownership
plumbing. A private runner now shares that plumbing while retaining the bounded
join and abort policies. Both callback invocations stay inside guarded async
blocks. The bounded byte-sink and inactivity runners receive the same callback
construction protection identified during the follow-up audit.
`cs check src/app/inbound_handler/stream_watch_support.rs` reports 10.00.

## Assessment round eleven

The issue assessment of head `01674819` identified bare multi-packet actor
handles passed by value to a timeout. The idle and active shutdown scenarios
now share a parameterized test with immediate guarded ownership, fallible sends
inside the guarded body and the original one-second natural-join bound. Actor
errors, join errors and timeout failures remain visible. The channel producer
in the same file also runs under awaited ownership.

The wider actor audit found the interleaved push test's actor and the shutdown
test's tracked actors. Those tasks now remain guarded until cleanup. Tracked
actors are all constructed before spawning, and all spawned tasks are reaped
before a timeout or actor error is reported. The delayed cancellation task in
the shutdown fixture is guarded as well. Shared connection-counter assertions
avoid duplication introduced by touching that file.

The timeout audit classified direct connection, server and actor handles
separately from client multiplex drivers, pool scheduler/acquisition tasks,
oneshot receivers and directly polled futures. The remaining by-value task
waits found by that search are client-side tasks, outside the server ownership
scope. No additional unguarded spawned actor remained in the audited paths.
`cs check` reports 10.00 for all three changed Rust files.

## Assessment round twelve

The issue assessment of head `3d6a62f1` found that the connector dual-failure
regression could abandon its running-server future after a failed peer capture
or a watchdog expiry. Request encoding now precedes server startup. The network
case lives in `connector_drain_tests.rs`, where peer-capture errors release any
parked work and await the connector operation. Watchdog expiry retains the
pinned future, releases the peer and awaits completion before returning its
error. Both expected failure and unexpected success release the peer, and an
unexpected returned server is explicitly shut down. Failed error assertions are
propagated after cleanup. The intentional bounded-drain failure and its
primary/secondary cause assertions remain intact.

The related panic-connector test shares the retaining watchdog and cleans up an
unexpected successful result before propagating a failed assertion or panic. A
failed parked-peer setup releases the handler before awaiting server shutdown.
A focused watchdog regression parks an operation until its release callback
runs, then checks a completion signal before accepting the timeout error.
`cs check` reports 10.00 for all three connector test modules.

## Assessment round thirteen

The assessments of head `1e3ab866` found that the panic-connector test
discarded an early-ready outcome and then polled the completed future again.
The held-drain observer now returns the owned outcome when ready. Its caller
releases the peer and settles that outcome directly, awaiting a returned
server's shutdown before reporting the failed held-drain assertion. Only an
observed pending attempt is polled again under the retaining watchdog.

The regression parameterizes the existing parked-connection scenario with an
unexpected immediately successful connector. It requires the held-drain
assertion error and samples the teardown count immediately after settlement,
before awaiting listener release. This exercises the returned server's awaited
cleanup and fails if a completed attempt is polled again. The original panic
case continues to require one completed teardown before propagation. `cs check`
reports 10.00 for the modified connector panic test module.

## Assessment round fourteen

The plan assessment of head `695ab1f9` found that the pair panic probes
discarded early outputs and consumed the pair attempt in their watchdog. A
shared `test_attempt` helper now retains a pinned operation and stores every
observed ready output. Repeated observations read the stored state, and final
settlement uses that outcome directly. Watchdog expiry releases held work and
awaits the retained operation. The pair panic test releases both gates, settles
any unexpected pair through explicit shutdown, and reaps its held client task
before propagating probe errors. Its early-pair regression drives both probes
against one completed future and checks listener refusal before accepting their
errors. The shared watchdog regression checks completion before timeout error
propagation.

The audit covered all `poll!` readiness predicates and timeout-wrapped attempts
in `src`, `tests` and `wireframe_testing`. Equivalent pair connect tests,
public connector tests and the connector BDD world now retain early outputs and
watchdog cleanup. Unexpected returned pairs and server handles are explicitly
shut down before failed postconditions propagate. The server runtime's direct
run futures, preamble-retention server operation and outer lifecycle property
case also retain ownership through their watchdogs. Property runtime plumbing
is colocated in `tests/common/server_harness_property_runtime.rs` to keep the
main property file below its size limit.

The remaining direct readiness predicates drive borrowed close, push, write or
handler futures without transferring a spawned server handle. Explicit
cancellation tests retain their intentional drop action and listener-release
assertions. A timeout borrowing an existing handle's `shutdown` retains the
handle itself and follows its configured bounded-drain contract. These differ
from discarding a future or ready outcome that owns the only running handle.
All touched Rust files report a 10.00 local CodeScene score.

## Assessment round fifteen

The assessments of head `7e2d661d` found that a watchdog's cooperative cleanup
could wait indefinitely after its release callback. Test operations now run
inside an independently timed, owned runtime. The outer deadline drops a
stalled operation and tears down its runtime before returning the deadline
error. Runtime teardown cancels and reaps async tasks, and the supervisor
checks that no tasks remain alive. Current-thread runtimes are the default. The
pair configuration panic case uses two workers because its synchronous
configuration callback waits for work on another worker. Explicit runtime drop
joins workers instead of leaving threads behind through `shutdown_timeout`.

The scope covers shared attempts, both connector watchdogs, pair connect and
panic tests, direct server-run tests, lifecycle property cases and the preamble
retention operation. The BDD connector world retains its runtime in an optional
slot so a timed-out step can consume and stop it before returning. Normal steps
retain the same runtime for the rest of the scenario. The two direct server-run
tests are colocated in `src/server/runtime/watchdog_tests.rs` to keep the
parent module below 400 lines. Unit tests share one crate-level test-only
attempt module. No production pair or server shutdown contract changes.

Permanently pending regressions exercise current-thread and two-worker runtime
supervision, an attempt with an empty release callback, and the corresponding
connector watchdog. They observe owned-future destruction before the outer
error returns. The runtime regression additionally waits for a spawned worker
to start and checks its destructor completion after the deadline, together with
a bounded elapsed-time assertion. Existing release-and-complete regressions
remain.

These deadlines apply to cooperative async work. An async runtime cannot
pre-empt non-yielding code or a blocking destructor; testing those behaviours
would require process isolation. Covered server paths do not use
`spawn_blocking` or `block_in_place`. All touched Rust files with executable
code report 10.00 in local CodeScene analysis.

## Formal review repairs

The first formal review of `f1f88b09` identified a second poll of completed
shutdown observers. Observer slots now record consumption so timeout cleanup
only aborts and awaits remaining tasks. The exchange runner preserves a body
failure when cleanup also fails. The codec refusal test reserves its address,
and the pool cancellation regression controls destructor progress explicitly.
The developer guide records the configured limit on connector panic cleanup.

Pool benchmark tests exercise warm-up failure, shutdown order, combined errors
and cleanup failures after successful measurements. The allocation and timing
paths share the same result selection helper. The pool scenario export also has
a paired compile-time check with and without Loom.

Negative controls that ignored warm-up and cleanup errors failed six cases.
Reversing shutdown order alone failed the pool-before-server assertion. Both
controls were removed before running the final gates.

## Assessment round sixteen

The assessments of head `abf92a56` found that a completed observer failure
could remain buffered inside a timed `join_all` and disappear when another
observer exceeded the bound. Observer diagnostics now live in a ledger outside
the timed future. Each handle is consumed and its failure recorded in the same
poll. Cleanup aborts only remaining observers, awaits every remaining result
and records abnormal server results and unexpected join failures before
reporting them together with the timeout. Requested cancellation is accepted.
Mixed panic/pending and abnormal-result/pending regressions require both
diagnostics and prove pending-observer destruction. Separate cleanup
regressions verify unconsumed abnormal results remain visible.

The three finite error-path servers in `tests/client_runtime.rs` now use
`run_and_join` and require their unit result. The oversized-frame server
signals after its assertion, and the test checks that signal after the guarded
join. The audit also changed the finite sample echo sessions to natural joins,
the finite fragmentation writer to a guarded finishing runner and the rejected
header's byte sink to bounded collection. The last case now requires no bytes
were written, after the peer has observed end-of-input. A finishing-writer
regression requires an explicit completion signal after the client body.

Remaining abort runners serve deliberately parked peers, open connections used
for observation, synthetic slow preamble peers or tests whose purpose is
supervisor cancellation. Those cases have no required finite server assertion
after their successful body. All eight changed Rust files report 10.00 in local
CodeScene analysis.

## Assessment round seventeen

The assessments of head `a1240710` identified unbounded joins newly introduced
for finite client-runtime servers and the finite fragmentation writer. Both
runners now use `run_and_join_within` with a two-second natural-completion
bound. They require a successful completed server result, preserve server and
join errors and report timeout only after the guard aborts and awaits the task.
Client-body errors retain precedence and reap the task without waiting for the
natural-completion bound. The earlier integration-test summary now describes
this current approach.

Paused-time regressions cover a server or writer that stays pending after its
body succeeds and a body that returns an early error while its task stays
pending. Both require the cancellation destructor's completion signal before
accepting the returned error. The timeout cases require the configured bound to
elapse; early-error cases require no virtual-time advance. Existing finite
writer and oversized-frame assertion-completion checks remain intact. All four
changed Rust files report 10.00 in local CodeScene analysis.

## Assessment round eighteen

The assessments of head `89e0a364` found an unbounded receiving-server join and
pair test bodies that could bypass explicit shutdown after a client error or
failed validation. The raw receiving runner now uses the same two-second
natural-completion bound as the writer. A pending receiver is aborted and
awaited before reporting timeout. The paused-time raw-server regression now
covers both writer and receiver stalls and early body errors, requiring their
destructor signal before accepting failure.

The reusable test-only helper `tests/common/pair_scenario.rs` runs callbacks
inside its caught async future, covering synchronous future construction and
polling panics. It always awaits the existing `WireframePair::shutdown`
contract, then returns the body error or resumes its panic. Shutdown errors
surface after successful bodies. Both pair-based fragmentation tests now use
that boundary. The first three cases in `tests/client_pair_harness.rs` also use
it, while the explicit-shutdown assertions remain inside the protected body and
the deliberate Drop tests keep their original action.

Pair regressions exercise a client body error and polling panic after a real
request, checking one completed connection teardown and synchronous listener
refusal before observing the body outcome. A separate ordinary callback panics
before returning its future and requires listener refusal before its panic is
observed. These regressions run inside the owned test-runtime outer deadline;
production pair shutdown remains unbounded. All changed executable Rust files
report 10.00 in local CodeScene analysis.

## Assessment round nineteen

The assessments of head `09706d60` identified the BDD fragmentation receiver's
unbounded join inside a step's `block_on`. The fixture now uses the shared
`server_guard::join_task` helper, which requires natural completion under the
existing two-second fixture bound and reports timeout after aborting and
awaiting the task. The helper is generic over the task's output, preserving
inner server I/O and application errors. Existing configurable connection joins
share its outcome classification.

The full `tests/fixtures` join audit found equivalent paths in send-streaming,
request-hook capture, client lifecycle, client preamble, stateful codec, client
runtime, unified codec and frame-codec recording worlds. They now use the same
bounded helper. Slow-I/O collection already rejected a still-running task
before joining; it also uses the helper for consistent classification without
changing that prerequisite. No unbounded `ServerTaskGuard::join` call remains
in the fixture tree. Mandatory abort-and-await teardown and the documented pair
shutdown contract remain intact.

Shared paused-time coverage requires task destruction before timeout reporting
and preserves the natural-completion grace. Additional cases require inner I/O
metadata and task panic diagnostics to survive. A regression installs a pending
receiver in the real fragmentation world, invokes collection through its
`block_on`, and checks the destructor signal before accepting the timeout,
while verifying the world's runtime is restored. All twelve changed Rust files
report 10.00 in local CodeScene analysis.

## Second formal review

The guide distinguishes the pair's unbounded shutdown from the generic
connector's five-second default. A compile-fail fixture checks that discarding
`ServerTaskGuard::is_running()` violates `unused_must_use`.

## Lessons

- `run_and_join(...).await?` yields the *server's* value, so a server task that
  itself returns `Result` needs
  `let (value, server_result) = ...; server_result?` to keep its error visible.
  `run_and_join::<_, BoxError, _>` with a `?` on the whole thing silently drops
  it.
- `Drop` cannot await, and `Handle::block_on` panics inside a runtime, so the
  awaited cleanup belongs on the paths that can still `await`; the guard's
  abort-on-drop fallback covers the rest.
- The `loom` UI fixture pins the exact export surface, so adding a re-export
  under `test_helpers` means regenerating a trybuild snapshot. Leaving the
  fixture untouched keeps the surface stable; `JoinOutcome` is a return type,
  not a separately gated export.
- The shared compiler pool and package-cache lock can stall a workspace-wide
  `cargo check` for a long time while other agents build. Gate runs queue
  behind them; report the `build-limits-status` and keep editing.
- `wireframe_testing` depends on `wireframe` with only the `testkit` feature, so
  `wireframe::test_helpers` is not compiled in its default build. A shared
  guard cannot be imported there; the pair keeps its local `AbortOnDrop` for
  the startup task. The root crate's integration tests and `src/client/tests/*`
  do see `test_helpers`, because the root dev-dependency enables `test-support`.
- Moving a builder chain (`.on_error(...)`, `.on_preamble_reply(...)`) inside
  a `run_guarded`/`run_and_join` body can trip Clippy's `excessive_nesting` at
  the innermost `async move`. Extracting the callback body into a named helper
  (a `fn` returning a `BoxFuture`, or a helper `async fn`) keeps the guarded
  body shallow.
- Rebinding `let body = body.as_slice();` before a closure trips
  `shadow_reuse`/`shadow_unrelated`. Use a distinct name (`body_slice`) or pass
  the slice inline.
- `let ((), ()) = ...` trips `let_unit_value`; bind `let _ = ...` instead.
- Clippy's `let_underscore_must_use` denies `let _ =` for a `Result`; bind a
  named `_cleanup` variable or `drop` the value explicitly. `Option` values
  such as `shutdown.take()` may still use `let _ =`.
- `run_and_join`/`run_guarded` closures need `E: From<JoinError>`; a bare
  `Ok(())` leaves `E` ambiguous between `TestError` and `io::Error`, so annotate
  `Ok::<(), TestError>(())`. Also, `abort_and_join` returns `Option<T>`, so
  `drop(...)` on the `Option<()>` trips `dropping_copy_types`; use `let _ =`.
- Whitaker's `module_max_lines` counts a file module's whole body span, so
  growing `src/test_helpers/server_task.rs` past 400 lines fails the gate once
  the guard plus its tests cross the limit. Split it into `server_task/mod.rs`
  (the guard) and `server_task/tests.rs` (the `#[cfg(test)]` tests, declared
  with `#[path = "tests.rs"]`), keeping each file under 400 lines.
- Three test modules crossed Whitaker's 400-line `module_max_lines` ceiling as
  the refactor grew them: `server_task`, plus `send_streaming` (407) and
  `unsolicited_stream` (424). Each was split into a child module file
  (`server_task/tests.rs`, `send_streaming_reports.rs`,
  `unsolicited_stream_burst.rs`, declared with `#[path = "..."]`), with the
  child using `use super::*;` so the parent's private imports stay visible.
- The 400-line limit is a repository rule for every Rust file, not just the
  ones the linter happens to reach. `tests/fixtures/*.rs` modules are counted by
  `module_max_lines` because the `bdd` test target pulls them in through
  `#[path]`, while a root-level `tests/*.rs` file is not — `main` carries
  `tests/server_streaming_backpressure_idle.rs` at 533 lines and passes. A gap
  in lint coverage is not an exemption: `tests/message_assembly_config.rs` was
  split to `tests/message_assembly_config/expiry.rs` once it crossed 400, and
  `tests/fixtures/client_fragmentation_assembly.rs` was trimmed to 399.
- Editing a source file while a gate chain is running makes that chain test
  stale sources, and starting a second chain only lengthens the shared compile
  queue. Finish every edit, then run one sequential chain (`typecheck` →
  `check-fmt` → `lint` → `test`) and let it run to completion.
- `pgrep -f "make test"` matches every other agent's gate on this host, so a
  watcher keyed on it never exits. Key watchers on the gate's own PID or on
  per-gate rc/marker files instead.
- Extracting a drain helper must preserve who owns the peer. Passing
  `&mut DuplexStream` into `Framed::new` made `drop(framed)` drop only a
  borrow, so the client stayed open, the server never saw EOF, and the
  connection join timed out after 120 s. The helper now takes the client by
  value, matching the original inline `drop(framed)` that closed the transport.
- A guarded body bounded as `F: FnOnce(&mut T) -> Fut` rejects an edition-2024
  `async |peer| ...` closure with `E0271`. Bound the callback as
  `F: AsyncFnOnce(&mut T) -> TestResult<R>` instead.
- A trailing `check(...)` inside an async closure returns `Result<(), String>`,
  which does not coerce to `TestResult<()>`; wrap it as `Ok(check(...)?)` or add
  `; Ok(())`.
- A panic-safety oracle needs more than a panic outcome: hold a connection in
  flight, poll the caught operation to show it stays pending across yields,
  release the peer, and only then assert the teardown count and resumed panic.
  Without the in-flight hold the test can pass even when cleanup does not wait.
- Move fallible setup (such as `build_frame`) before the spawn boundary so an
  early `?` cannot return while a server guard still owns a running task.
- CodeScene flags duplicated `catch_unwind` settlement blocks as code
  duplication; extracting one `settle_outcome` helper that aborts and awaits on
  error or panic removes the duplication cleanly.
- Root-level `tests/*.rs` files are not covered by Whitaker's
  `module_max_lines`, but `wireframe_testing/src/*.rs` modules are. Splitting a
  large test module into a `#[path]` child file requires module-level `//!`
  docs in the child and explicit imports from `super`.
- `make test` does not catch a stale trybuild `loom_non_loom_exports.stderr`
  snapshot: that fixture compiles only under `--cfg=loom` in `make test-ui` and
  CI. Refresh the expected diagnostic whenever the non-loom export list changes.
- Clippy's `shadow_reuse`/`shadow_unrelated` also applies to closure parameters
  and captured `Arc` bindings. Rename the outer binding or captured clone when
  introducing an async closure parameter, and run workspace Clippy before the
  long test gate rather than after it.
- The local six-target gate chain does not run the standalone feature-gate
  consumer (`make test-feature-gate`) or `make test-pool-no-metrics`, both of
  which CI's `build-test` runs. A `#[cfg(feature = "testkit")]` import that
  also serves a non-testkit helper compiles in the workspace but fails the
  consumer's all-features Clippy build. Run those two targets before pushing any
  `src/test_helpers` feature-gating change.
- A fallible wait between a setup helper returning a guarded value and the
  guarded runner taking ownership reopens the unowned-drop gap. Move such waits
  (including progress reporting that must follow them) inside the guarded body
  so failures and panics settle through the runner.
- A panic-drain oracle that only counts teardowns after awaiting other tasks
  can let a late teardown pass the assertion. Gate the teardown callback
  itself, poll the caught attempt while the gate is held, release it, and
  sample the teardown count before awaiting unrelated tasks.
- When a test takes a server guard out of a slot before fallible reads or
  waits, an error or panic drops the guard with only its abort-on-drop
  fallback. Leave the guard in the slot until those steps finish, or run them
  inside a guarded body.
- Invoking a callback such as `body(self.addr)` *before* starting
  `run_and_join` leaves a synchronous panic outside the guard's unwind
  boundary. Call the callback inside the guarded async future so both a panic
  during future construction and an async error reap the server.
- Returning a live `ServerTaskGuard` from setup defers cleanup to the caller;
  any fallible connection step in between can still return early and drop the
  guard without awaiting. Wrap setup and body in one guarded runner instead.
- A synchronous `connect_timeout` probe on a current-thread runtime cannot
  yield to the abort-on-drop task, so a listener left open by unawaited cleanup
  still accepts the probe and fails the test. Async connection probes can race
  with the runtime running the pending abort.
- `bb8`'s pool builder constructs slots lazily here, so `build_pooled_client`
  does not naturally fail during construction. Extracting the cleanup path into
  a helper with an injectable builder lets unit tests exercise the error branch
  without changing the public test-support API.
- CodeRabbit's pre-merge table is not refreshed by every assessment reply.
  Reconcile its saved failed rows explicitly and add discriminating tests; do
  not wait for a formal review to discover stale warnings.
- Adding two entries to `tests/compile_error.rs` pushed its registration helper
  over CodeScene's Large Method threshold. Splitting an existing coherent group
  of fixtures into its own helper kept the file at a 10.00 score.
- Extracting shared classifiers from inline closures can make neighbouring
  tests textually identical and newly trip CodeScene's duplication rule.
  Parameterize the shared scenario with a small selector enum rather than
  leaving duplicated test bodies or adding a suppression.
- Clippy's `let_underscore_must_use` denies `let _ = channel.send(())` on
  `oneshot::Sender` results; bind the ignored result as `_send_result`. Its
  `shadow_same` lint also denies rebinding a closure parameter to the same name
  (`let mut router = router`); rename the outer parameter instead.
- A standalone consumer test built without `test-support` can keep unwind-safe
  cleanup by holding the pending `JoinHandle` outside the `catch_unwind`
  boundary, then aborting and awaiting it after the caught error or panic. This
  preserves the feature-off build while still reaping on every exit path.
- Touching a BDD fixture with pre-existing duplicated methods charges that
  duplication to the change; extract the shared mapped-stream collector rather
  than suppressing the finding. In a regression that creates several probe
  runtimes, give each binding a distinct name to satisfy `shadow_unrelated`.
