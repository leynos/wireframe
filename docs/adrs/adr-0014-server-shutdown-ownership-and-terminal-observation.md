# Architectural decision record (ADR) 014: server shutdown ownership and terminal observation

## Status

Proposed.

First proposed on 2026-09-20 in issue
[#657](https://github.com/leynos/wireframe/issues/657).

## Date

2026-09-20.

## Context and problem statement

`WireframeServer::run_with_shutdown` owns its cancellation token and task
tracker as local state. A caller may resolve the supplied shutdown future, or
abort the supervisor task, but neither operation gives it an awaitable proof
that accept loops have exited and the listener has been released. A retained
join handle can expose an abort or panic, but callers commonly do not own one,
and an aborted handle does not establish that the workers have drained.

This makes deterministic listener hand-off impossible for test harnesses,
restart supervisors, and deployment orchestrators without probing the socket.
It also lets a panicking supervisor be silently detached when nobody retained
its join handle.

ADR 013 sections 9 and 10 establish the required vocabulary for the client
pool: an awaitable shutdown protocol, non-blocking shutdown delivery, retained
task observation, and a distinct abnormal-termination outcome. This ADR
complements that decision by applying those sections to the server runtime. It
does not supersede ADR 011, ADR 012, or ADR 013.

## Traceability

This ADR governs the server-runtime half of Epic
[#635](https://github.com/leynos/wireframe/issues/635).

Primary code surfaces:

- `src/server/runtime/mod.rs` and `src/server/runtime/server/mod.rs`;
- `src/server/runtime/supervisor.rs`;
- `src/server/shutdown.rs`;
- `src/server/error.rs`;
- `src/metrics/mod.rs`.

Related issues and decisions:

- Epic [#635](https://github.com/leynos/wireframe/issues/635);
- ADR 011 proposal [#636](https://github.com/leynos/wireframe/issues/636),
  especially requirements R5 and R6;
- ADR 012 proposal [#637](https://github.com/leynos/wireframe/issues/637);
- ADR 013 proposal [#638](https://github.com/leynos/wireframe/issues/638),
  sections 9 and 10;
- [#642](https://github.com/leynos/wireframe/issues/642), application
  preparation before readiness;
- [#656](https://github.com/leynos/wireframe/issues/656), cancellation when
  the foreground supervisor future is dropped;
- [#657](https://github.com/leynos/wireframe/issues/657), this implementation.

## Decision drivers

- Let callers request shutdown without waiting for mailbox capacity or a task.
- Provide a single awaitable terminal outcome after listener release.
- Preserve graceful draining for in-flight connection tasks.
- Retain the supervisor join handle until its terminal state is observed.
- Report a supervisor crash distinctly from clean shutdown and startup errors.
- Keep cloneable public control separate from single-owner runtime state.
- Reuse the vocabulary and lifecycle pattern settled by ADR 013.

## Options considered

### Option A: retain foreground-only shutdown

Continue requiring callers to own `run_with_shutdown` and arrange their own
shutdown future. This preserves the public API, but cannot establish listener
release after an abort and leaves detached supervisor failure unobserved.

### Option B: return a cloneable shutdown control with terminal observation (preferred)

Prepare the application, move the running state into one supervisor task, and
return a cloneable control handle. `stop()` cancels a token immediately;
`drained()` observes one terminal descriptor published after the supervisor
closes and drains its tracker. A separate observer exclusively owns the
supervisor join handle.

### Option C: send shutdown through a bounded command mailbox

An actor mailbox could acknowledge shutdown explicitly. The accept-loop runtime
does not otherwise need an actor protocol, and a full mailbox can delay the
very command needed to make progress unless it reserves shutdown capacity.

| Topic                       | Option A: foreground only | Option B: control and observer | Option C: mailbox       |
| --------------------------- | ------------------------- | ------------------------------ | ----------------------- |
| Non-blocking stop           | Caller-dependent          | Yes, cancellation token        | Needs reserved capacity |
| Awaitable listener release  | No                        | Yes                            | Yes                     |
| Join-handle observation     | Incidental                | Required                       | Required                |
| New coordination state      | None                      | One terminal descriptor        | Command protocol        |
| Preserves server simplicity | Partial                   | Yes                            | No                      |

_Table 1: Trade-offs for server shutdown ownership._

## Decision outcome

Adopt Option B.

### 1. Cloneable control over single-owner state

`ServerShutdown` is a cloneable control handle over a single shared inner
state. Cloning only increases that state root's reference count; it does not
clone the listener, prepared application, tracker, or supervisor. This is the
legitimate shared-handle shape retained by ADR 011 R6. The supervisor task
alone owns the coupled runtime state, satisfying ADR 011 R5's single-owner
rule. If the terminal protocol later acquires coupled transitions beyond this
one terminal descriptor, it must become an actor rather than distribute those
invariants across handle clones.

For screen readers: the figure shows one running supervisor owning the listener
and tracker. Many cloneable `ServerShutdown` controls can cancel the shared
token and receive the same terminal descriptor. One observer owns the
supervisor join handle until it publishes that descriptor.

```text
ServerShutdown clones ── stop() ──> CancellationToken
        │                                  │
        └──── drained() <── watch outcome <┴── observer <── JoinHandle
                                                    │
                                             supervisor task
                                             listener + tracker
```

_Figure 1: Server shutdown ownership and terminal observation._

For screen readers: the sequence shows the caller spawning the server,
requesting shutdown through `ServerShutdown`, and awaiting the observer's
terminal outcome after the supervisor closes and drains the tracker.

```mermaid
sequenceDiagram
    participant Caller
    participant Server as WireframeServer
    participant Control as ServerShutdown
    participant Supervisor
    participant Tracker as TaskTracker
    participant Observer

    Caller->>Server: spawn()
    Server->>Server: prepare_application()
    Server->>Supervisor: tokio::spawn()
    Server->>Observer: observe_supervisor_termination()
    Server-->>Caller: ServerShutdown
    Caller->>Control: stop()
    Control->>Supervisor: CancellationToken::cancel()
    Supervisor->>Tracker: close()
    Supervisor->>Tracker: wait()
    Tracker-->>Supervisor: tracked work drained
    Supervisor-->>Observer: JoinHandle completion
    Observer->>Control: publish terminal outcome
    Caller->>Control: drained()
    Control-->>Caller: Ok(())
```

_Figure 2: Server spawn, shutdown request, tracker drain, and terminal
acknowledgement._

For screen readers: the state diagram shows the server moving from running to
draining after a stop request or supervisor completion, then reaching either a
clean terminal state after tracker drain or an abnormal terminal state after an
unexpected supervisor exit.

```mermaid
stateDiagram-v2
    [*] --> Running
    Running --> Draining: stop()
    Running --> Draining: supervisor completion
    Draining --> Clean: tracker drained
    Draining --> AbnormalTermination: supervisor panic or unexpected exit
    Clean --> [*]
    AbnormalTermination --> [*]
```

_Figure 3: Server lifecycle from running through clean or abnormal termination._

### 2. Non-blocking cancellation and drain acknowledgement

`stop()` calls `CancellationToken::cancel()`. It is synchronous, idempotent,
and cannot wait behind a saturated component. The supervisor reacts by stopping
accept loops, then closes its `TaskTracker` and awaits it. Connection tasks are
still tracked without receiving the cancellation token, so their existing
graceful-drain semantics do not change. A `DropGuard` in the shared inner state
also requests cancellation when the final `ServerShutdown` clone is dropped.
Callers that need to observe the terminal outcome retain a clone and await
`drained()` before dropping it.

`drained()` waits for the terminal descriptor. A clean descriptor is published
only after the supervisor has returned from its tracker drain; therefore a
successful result proves every accept loop has exited and the listener has been
released. Concurrent callers observe the same descriptor.

### 3. Observe abnormal termination

The observer retains the supervisor `JoinHandle`. A join panic or unexpected
supervisor failure publishes `ServerError::AbnormalTermination` with the
captured diagnostic message, emits the error-level
`server_supervisor_abnormal_termination` event, and increments
`wireframe_server_supervisor_abnormal_terminations_total`. A cancelled join
also publishes `AbnormalTermination`, but uses the separate
`server_supervisor_cancelled` event and does not increment the abnormal
termination counter. The panic message is not a metric label, so the metric
remains low-cardinality.

Application factory and preparation failures remain the typed startup errors
introduced by #642. They occur before `spawn()` returns a control handle and
are not reported as supervisor crashes.

## Consequences

### Positive

- A caller can deterministically hand off a listener after `drained()`.
- Saturation cannot deadlock shutdown delivery.
- Supervisor panics are no longer silently detached.
- Clean stops, startup failures, and abnormal termination remain
  programmatically distinguishable.
- The server adopts ADR 013's established lifecycle vocabulary.

### Negative

- `spawn()` is asynchronous because preparation must preserve #642's typed
  startup failures before a running handle exists.
- The implementation adds a terminal watch channel and observer task.
- The public contract exposes one additional lifecycle type and error variant.

## Rejected shortcuts

- Do not make callers poll the listener: it is timing-dependent and cannot
  prove all accept loops have exited.
- Do not abort the supervisor as the shutdown protocol: cancellation does not
  establish a completed drain.
- Do not drop the supervisor join handle: that hides panic information.
- Do not route shutdown only through a potentially saturated mailbox.
- Do not pass the stop token into connection tasks: that would change graceful
  drain, which is out of scope.
- Do not convert #642 startup errors into `AbnormalTermination` merely to make
  terminal descriptors cloneable.

## Migration plan

1. Keep `run()` and `run_with_shutdown()` unchanged for foreground users.
2. Add `ServerShutdown`, terminal observation, abnormal error reporting, and
   observability to the bound-server runtime.
3. Move lifecycle consumers that need deterministic listener hand-off to
   `spawn()`, `stop()`, and `drained()`.
4. Update the testing lifecycle harness separately; it is a consumer, not part
   of this runtime contract.

## Verification

- Request shutdown, await `drained()`, and verify the address immediately
  refuses connections.
- Keep one connection in flight across `stop()` and verify it continues to
  drain before `drained()` resolves.
- Panic the supervisor observer input and verify the abnormal error, structured
  error event, and counter.
- Race several stop and drain callers and verify they converge to one outcome.
- Stop a busy server and verify delivery is synchronous while the eventual
  drain completes.
- Run formatting, type checking, linting, unit, and integration suites.

## Outstanding decisions

- The testing harness migration is tracked separately and may choose its own
  convenience wrapper over `ServerShutdown`.
- Automatic restart after `AbnormalTermination` remains out of scope, matching
  ADR 013 section 10.

## Addendum: 2026-11-14 — bounded drain for an unreadable peer

Issue [#874](https://github.com/leynos/wireframe/issues/874) moved server
connections onto `ConnectionActor` so handlers can stream responses. That
change makes the _Rejected shortcuts_ bullet "Do not pass the stop token into
connection tasks: that would change graceful drain, which is out of scope" too
broad, and it refines the _Verification_ bullet about a connection draining
across `stop()`. Both are superseded to the extent below; the rest of each
section stands.

### Superseded: the rejection of the stop token in connection tasks

Connections now receive the stop token, but **only as a bound on work that
cannot make progress**: a frame write that would otherwise block forever, and a
response wait whose producer has stopped yielding. The distinction the original
bullet protects is preserved:

- A connection keeps running across `stop()` and still drains a response whose
  peer is reading. Its writes complete normally and its completion hook runs.
- A frame write still pending when the connection stops is abandoned, because
  it could otherwise block forever on a peer that stopped reading and the drain
  would never resolve.
- A response wait is bounded rather than abandoned: the drive switches to a
  bounded drain, where each wait for the next event keeps one idle grace before
  the response is cancelled. A producer that never yields again therefore
  cannot hold the connection, its gauge, or the server drain open.
- A peer that becomes unobservable mid-write is treated separately: the write
  keeps its idle grace first, and is abandoned only if the whole grace passes
  without the sink accepting it.

Graceful drain therefore still drains; it no longer waits indefinitely for a
peer that will never read or a producer that yields nothing. The bounded writes
are `ConnectionActor::flush_or_cancel` (stream, multi-packet, and immediate
`Single`/`Vec` responses) and the prepared path's terminator write in
`src/app/frame_handling/response.rs`. The bounded wait is the bounded drain in
`src/connection/peer_close.rs`, which arms the idle grace around each wait for
the next event.

### Refined: what "continues to drain" must demonstrate

The verification bullet stays, with its limit made explicit: a connection in
flight across `stop()` must drain a **readable** peer's response. A peer that
has stopped reading is expected to be abandoned once the write is pending at
shutdown time, or once its idle grace expires. Verification must cover both
halves, because only the second one is visible without a stalled sink.

### Mechanism: shutdown bounds writes and waits, it does not preempt the drive

The drain contract needs a mechanism rather than an intention, so the actor
carries an explicit policy, `abandon_response_on_shutdown`:

- The direct actor API keeps the default, where a cancelled shutdown token ends
  the response drive before another frame is written. `ConnectionActor::run`
  and its `shutdown_signal_precedence` and `interleaved_shutdown_during_stream`
  tests define that contract.
- A prepared server connection clears it in `build_connection_actor`. `stop()`
  then bounds every write, through `ConnectionActor::flush_or_cancel` for
  buffered frames and `write_frame_bounded` for the protocol terminator,
  without terminating the drive. It also bounds the next response wait: the
  drive switches to a bounded drain, where each wait for the next event keeps
  one idle grace before the response is cancelled.

The peer's idle grace is the second half of the bound: a write that is pending
when the peer can no longer be observed keeps one grace to complete before it
is abandoned, and a wait for an event that never arrives is bounded by the same
grace. Both halves are exercised by `tests/server_shutdown_streaming.rs`, which
stops the server mid-response and requires every frame, the terminator, and the
completion hook to arrive, and by the unit tables for a drained versus
abandoned stream and for an abandoned terminator.

## Addendum: connection tasks observe the worker stop token (2026-11-14)

The sentence in section 2 that says connection tasks are tracked without
receiving the cancellation token, and the rejected shortcut "Do not pass the
stop token into connection tasks", describe the runtime before issue
[#874](https://github.com/leynos/wireframe/issues/874). That change gave the
prepared connection path a bound for a peer that stops reading: the accept loop
now hands each accepted connection a clone of the worker shutdown token, and
the connection loop derives a child token from it so its own exit guard cancels
only that connection.

This amendment supersedes both statements. A cancelled worker token now reaches
every accepted connection:

- a connection blocked writing to a peer that stopped reading abandons the
  pending write instead of pinning its task;
- a queued frame that the peer can accept at that moment is still flushed;
  a frame whose queue collection or write is still pending is dropped, and once
  a handler run has delivered a push batch the stop can win before the next
  queued batch is selected;
- `drained()` still proves every connection task has returned, because the
  tracker drain is unchanged.

The trade-off is deliberate. A server stop bounds each stalled wait and write
even when a peer stops reading, and losing queued pushes is acceptable where
the alternative is a connection that never ends. Issue
[#875](https://github.com/leynos/wireframe/issues/875) adds the push path this
bound applies to, and the users' guide documents the resulting shutdown
behaviour.

The rest of this ADR is unchanged.

## Addendum: 2026-11-25 — the listener is released when the accept loops exit

Issue [#974](https://github.com/leynos/wireframe/issues/974), a follow-up to
the roadmap 17.3.3 plan in
[#655](https://github.com/leynos/wireframe/pull/655), found that this ADR's
decision-2 guarantee "a successful result proves every accept loop has exited
and the listener has been released" was true, but the ADR never said when the
release happened relative to in-flight work. The supervisor held its own
`Arc<TcpListener>` for the whole of `run_with_shutdown`, including the final
tracker wait, so the listener stayed bound after every accept loop had exited
whenever a request was still in flight. Its figure and its drain section
accordingly showed the supervisor owning the listener for the entire run.

The supervisor now drops its own listener handle immediately after spawning the
accept loops, before it records the startup outcome or signals readiness. Every
loop already holds a clone, so the supervisor has no further use for one: the
socket's lifetime becomes exactly the accept loops' lifetime, and it closes
when the last loop exits.

This addendum supersedes the ownership shown in decision 2's figure and its
"the listener has been released" clause, and the corresponding sentence in
section 2:

- the listener is released when the accept loops exit, independently of
  whether in-flight connection tasks have finished; either may complete first;
- a handler that never returns therefore no longer pins the port, and
  connections made during the drain are refused instead of sitting unaccepted
  in the backlog;
- `drained()` is unchanged: a clean outcome still proves the tracker drained,
  so it still waits for in-flight requests, and the release it reports has
  already happened.

The trade-off is deliberate and narrow, and it is the one the issue measured.
If every accept loop ended unexpectedly while the supervisor was still running,
the socket now closes where it previously stayed bound with nothing accepting
on it; a bound socket that nobody accepts on is the worse of the two states.
The graceful drain is unchanged, so this is a statement about when the socket
closes, not about whether in-flight work completes. In particular, a request
that has not yet produced a response can still be abandoned by the stop, and a
stalled response can be cancelled; a completed handler response is not
guaranteed for work that had not started writing.

The rest of this ADR is unchanged.

## Addendum: 2026-12-04 — a stop with a drain deadline

Issue [#1017](https://github.com/leynos/wireframe/issues/1017) adds
`ServerShutdown::stop_with_drain(deadline)`, decided in
[ADR 027](adr-0027-server-initiated-connection-close.md). It answers a need
this ADR's addenda left open: an application could broadcast a farewell and call
`stop()`, but `stop()` may discard a queued push, so the application could not
arrange for the frame to be written first.

`stop()` is unchanged, and so is everything the earlier addenda say about it. A
drain is a second, separate request with a two-step protocol:

- the supervisor cancels a token that only the accept loops observe, so they
  exit and release the listener exactly as the 2026-11-25 addendum describes,
  while accepted connections keep running;
- every connection treats the drain signal as a graceful close bounded by the
  server's deadline: it stops reading, finishes the reply it is writing, writes
  the frames already queued on its push lanes, and ends; and
- the worker stop token is cancelled only once the drain is over, which is
  when every tracked task has finished, when the deadline passes, or when
  `stop()` is called meanwhile.

This addendum supersedes two statements for a drain only:

- the 2026-11-14 addendum "connection tasks observe the worker stop token"
  says a queued frame "whose queue collection or write is still pending is
  dropped". During a drain such a frame is written, up to the deadline;
- decision 2's figure shows one token for accept loops and connections. The
  accept loops now observe a child of the worker token, so cancelling the
  worker token still stops both, and a drain can stop the loops alone.

The trade-off is the one the earlier addenda protect. A peer that stops
reading, or a handler that never returns, must not pin the drain, so the
deadline is a hard bound on connection work: when it passes, each connection
drops its remaining work and the worker stop token is cancelled as `stop()`
would cancel it. The deadline does not bound a teardown callback, which is
never cut short, so `drained()` can still be pending after the deadline while
one runs. `drained()` is otherwise unchanged and still proves every tracked
task has returned. A `stop()` during a drain applies `stop()`'s own rules at
once — a write that would block is abandoned — but it does not preempt a
handler, which keeps its connection until the drain deadline. A foreground
`run_with_shutdown` has no drain control; its stop behaves as before.

The rest of this ADR is unchanged.

## References

- [ADR 011: runtime ownership and task-lifetime boundaries](adr-0011-runtime-ownership-and-task-lifetime-boundaries.md)
- [ADR 012: prepared application templates and connection-local runtimes](adr-0012-prepared-application-templates-and-connection-local-runtimes.md)
- [ADR 013: single-owner client-pool scheduler and slot graph](adr-0013-single-owner-client-pool-scheduler-and-slot-graph.md)
- [ADR 027: server-initiated connection close](adr-0027-server-initiated-connection-close.md)
- [Issue #657](https://github.com/leynos/wireframe/issues/657)
