# Architectural decision record (ADR) 013: single-owner client-pool scheduler and slot graph

## Status

Accepted on 2026-11-26 by the repository maintainer following implementation
review in [#649](https://github.com/leynos/wireframe/issues/649). The decision
text below is retained unchanged; the resolved questions, implemented topology,
corrections, and deferred follow-up are recorded in
[Acceptance and implementation outcome](#acceptance-and-implementation-outcome-2026-11-26).

First proposed on 2026-08-08 in issue
[#638](https://github.com/leynos/wireframe/issues/638); imported and refined on
2026-08-23 following design review.

## Date

2026-08-23.

## Context and problem statement

The client pool has one conceptual scheduler, one fixed set of physical socket
slots, and many logical handles and leases. Before Phase 2, its ownership graph
was substantially more distributed. `WireframeClientPool` wrapped one
`Arc<ClientPoolInner>` shaped as:

For screen readers: The following tree shows the pre-Phase 2 ownership graph —
`Arc<ClientPoolInner>` holds a shared slice of `Arc<PoolSlot>` values, each
containing an `Arc<Semaphore>`, alongside an `Arc<PoolScheduler>` combining a
`Mutex<SchedulerState>`, an `AtomicBool` service guard, and spawn-on-demand
service tasks.

```text
Arc<ClientPoolInner>
  ├── Arc<[Arc<PoolSlot>]>
  │       └── Arc<Semaphore>
  └── Arc<PoolScheduler>
          ├── Mutex<SchedulerState>
          ├── AtomicBool service guard
          └── spawn-on-demand service tasks
```

_Figure 1: Client-pool ownership graph before Phase 2._

That graph created several costs and reasoning hazards:

- `ordered_slots()` clones every `Arc<PoolSlot>` for each acquisition;
- boxed permit futures default to `'static` and therefore own those slot
  clones even though the race is scoped to one acquisition;
- a lease owns both an `Arc<PoolSlot>` and optionally an
  `Arc<ClientPoolInner>` for release notification;
- dropping a lease can clone the pool and scheduler roots and spawn
  `service_waiters` even when the waiter queue is empty;
- fairness state, restart logic, waiter cancellation, shutdown, and capacity
  notification are divided between a mutex, atomics, callers, and transient
  tasks;
- the distributed model made race recovery difficult enough that the
  `has_waiters` mutation survivor is accepted as an untested interleaving
  ([#593](https://github.com/leynos/wireframe/issues/593)); shutdown refusal,
  slot rotation, and draining queued waiters are now covered by
  `src/client/tests/pool_lifecycle.rs`, and scheduler bookkeeping relies on
  `std::sync::Mutex` poison recovery
  ([#539](https://github.com/leynos/wireframe/issues/539)). Those lifecycle
  tests synchronize on the per-pool `PoolTaskChurnObserver` from
  [#639](https://github.com/leynos/wireframe/issues/639) rather than a
  test-only scheduler seam: its `capacity_waits` counter proves an acquisition
  passed the initial shutdown check and genuinely parked, which is the property
  the drain test depends on. Observing it is passive, so the assertion cannot
  perturb the pool it measures;
- [#550](https://github.com/leynos/wireframe/issues/550) requires bounded
  waiter admission, which adds another invariant to distributed scheduler state.

The scheduler is already actor-shaped in behaviour: callers submit requests,
one authority orders them, and replies return through oneshot channels. Its
ownership model should make that authority explicit.

## Prior art

The mainstream Rust connection pools all avoid a central scheduler task: sqlx
gates acquisition with a fairness-configurable semaphore and bounds waiting by
an acquire timeout;[^1] deadpool advertises "no background task" as a feature
and admits callers through a `tokio::sync::Semaphore`;[^2] bb8 uses lock-based
state with a FIFO/LIFO `QueueStrategy`.[^3] None of them, however, provides
Wireframe's contract of per-logical-handle round-robin fairness across a fixed
slot set, and none needs a single admission point for bounded waiter counts.
That fairness contract is not axiomatic: it is recorded in the client design
document's scheduling model
([`wireframe-client-design.md`](../wireframe-client-design.md)), which makes
`PoolFairnessPolicy::RoundRobin` the default so stable logical sessions take
turns under repeated contention, and it is exercised by the
`client_pool_handle` behavioural suite
(`tests/features/client_pool_handle.feature` and its fixtures). Those
requirements are what motivate a central authority here, and the current
spawn-on-demand servicing already pays for one without gaining its benefits.

The persistent-actor shape follows the pattern described by Alice Ryhl: one
task exclusively owns the state, commands arrive through a bounded mailbox with
oneshot replies, mailbox closure is the shutdown signal, and cycles between the
actor and its handles must be avoided.[^4] A bounded mailbox also gives
admission control a natural home, which the semaphore-only pools lack. sqlx's
history is a caution for the waiter queue: its early list-of-waiters design
leaked entries when acquisitions were cancelled, and the fix was RAII-based
cancel safety rather than explicit list removal — the same discipline the
scheduler actor must apply when pruning abandoned oneshot receivers.[^1]

## Traceability

This ADR governs the client-pool half of Epic
[#635](https://github.com/leynos/wireframe/issues/635) and implements ADR 011's
single-owner coordination rule.

Primary code surfaces:

- `src/client/pool/client_pool.rs`;
- `src/client/pool/scheduler/mod.rs`;
- `src/client/pool/handle.rs`;
- `src/client/pool/lease.rs`;
- `src/client/pool/slot.rs`;
- `src/client/pool/policy.rs`;
- `src/client/pool/sync.rs`.

Related issues:

- Epic [#635](https://github.com/leynos/wireframe/issues/635);
- ADR 011 proposal [#636](https://github.com/leynos/wireframe/issues/636);
- [#535](https://github.com/leynos/wireframe/issues/535), scheduler
  state-transition simplification;
- [#539](https://github.com/leynos/wireframe/issues/539), pool
  poison-recovery integration coverage;
- [#548](https://github.com/leynos/wireframe/issues/548), cancellation can
  return a dirty socket;
- [#550](https://github.com/leynos/wireframe/issues/550), blocked waiter
  admission is unbounded;
- [#593](https://github.com/leynos/wireframe/issues/593), shutdown and
  slot-rotation mutation survivors.

Implementation of this ADR is sequenced through:

- [#645](https://github.com/leynos/wireframe/issues/645), `PoolCore` and
  index-based pooled leases;
- [#646](https://github.com/leynos/wireframe/issues/646), borrowed pool-slot
  permit races without per-slot `Arc` cloning;
- [#647](https://github.com/leynos/wireframe/issues/647), persistent
  scheduler actor replacing spawn-on-demand servicing.

## Decision drivers

- Give scheduler invariants one owner.
- Eliminate scheduler task creation from the acquire/drop hot path.
- Avoid O(pool-size) slot refcount operations per acquisition.
- Preserve FIFO and round-robin fairness semantics.
- Integrate bounded waiter admission and cancellation handling.
- Keep pool shutdown deterministic and awaitable.
- Avoid strong-reference cycles between the scheduler task and public pool
  handles.
- Preserve `OwnedSemaphorePermit` where a permit must outlive a borrowed
  acquisition future.

## Options considered

### Option A: retain the current mutex and spawn-on-demand service model

Add an empty-queue fast path before `kick`, lifetime-parameterize permit
futures, and remove nested slot Arcs independently.

This can remove much of the overhead with smaller changes, but scheduler
ownership remains distributed between a mutex, atomics, lease drops, and
transient tasks. Adding bounded waiters and robust cancellation would increase
that coordination surface.

### Option B: use a persistent scheduler actor with command/reply messages (preferred)

Run one long-lived task per pool. It owns `SchedulerState`, waiter queues,
fairness rotation, admission counts, and grant sequencing. Pool handles send
commands; the scheduler returns leases or errors through oneshot replies.

Store physical slots by value behind one shared pool-core root. Leases identify
a slot by index rather than owning a second slot Arc.

### Option C: remove the central scheduler and let acquisitions race permits directly

Each caller races slot permits and applies local rotation. This minimizes
central machinery but cannot preserve logical-handle fairness without
rebuilding shared coordination elsewhere.

### Option D: use an async mutex around scheduler state without service tasks

Each acquisition locks state, enqueues, and attempts to grant work directly.

This removes transient task spawning but lets arbitrary caller tasks become
scheduler executors. Cancellation and fairness transitions still occur under
distributed ownership, and lock hold times become more delicate.

### Option E: semaphore-gated admission with a rotation lock and no service tasks

Adopt the sqlx/deadpool shape: one pool-wide fair `tokio::sync::Semaphore` for
capacity, an acquire timeout plus a bounded admission count for
[#550](https://github.com/leynos/wireframe/issues/550), a small synchronous
mutex touched only for slot rotation, and RAII permit drop as the entire
release path.

This eliminates tasks, mailboxes, shutdown protocols, and command-ordering
hazards, and it matches three production-proven pools. It is rejected because
it cannot preserve the per-logical-handle round-robin contract evidenced above
— fairness degrades to semaphore FIFO with best-effort rotation — and because
[#550](https://github.com/leynos/wireframe/issues/550) needs a typed admission
rejection, not only a timeout. If that contract were ever relaxed, this option
should be re-evaluated first.

| Topic                        | Option A: incremental | Option B: scheduler actor | Option C: no scheduler | Option D: async mutex | Option E: semaphore only |
| ---------------------------- | --------------------- | ------------------------- | ---------------------- | --------------------- | ------------------------ |
| Single ownership of state    | Weak                  | Strong                    | None                   | Weak                  | Medium                   |
| Hot-path task spawning       | Reduced               | Eliminated                | Eliminated             | Eliminated            | Eliminated               |
| Fairness preservation        | Good                  | Good                      | Poor                   | Good                  | Partial                  |
| Bounded-admission fit (#550) | Awkward               | Natural                   | Poor                   | Awkward               | Timeout-only             |
| Change size                  | Small                 | Large                     | Medium                 | Medium                | Medium                   |

_Table 1: Trade-offs for the client-pool scheduler ownership model._

## Decision outcome

Adopt Option B.

### 1. One persistent scheduler task per pool

Creating a pool starts one scheduler task. The task owns:

- FIFO and round-robin waiter queues;
- logical handle bookkeeping;
- fairness rotation state;
- bounded-waiter admission state;
- whether a slot-permit acquisition is currently pending;
- shutdown and drain transitions.

No lease drop or acquire call spawns an additional scheduler service task.

The actor loop must remain responsive while a grant is pending: it `select!`s
over shutdown, its mailbox, and any pending permit race, and no command handler
awaits unboundedly inline. Bookkeeping per event is bounded rather than
constant: admission prunes cancelled waiters, which visits every queued waiter
and every registered handle, so the cost is bounded by `max_waiters` and the
handle count. The pending race is held in a loop-scoped `Option<PendingGrant>`.
That guard owns only the boxed future; the race borrows an `Arc<PoolCore>`
clone held by the loop, so the task stores no self-referential borrow and no
separate "servicing" flag exists to be left set. Only a completed or failed
race clears the option — a command leaves an in-flight race in place so
capacity release stays level-triggered — and ending the loop drops the guard,
which cancels the race and any semaphore waiter it registered. A permit won for
a waiter whose reply channel has already closed is dropped, and the grant loop
immediately selects the next live waiter.

Replacing the current inline mutex-plus-`try_acquire` acquisition with a
command/reply round trip regresses the uncontended path from sub-microsecond to
microsecond-class latency. The implementation must either preserve an
uncontended fast path that cannot violate the fairness invariants, or
demonstrate through the named uncontended benchmark in the Verification section
that the actor round trip meets an explicitly stated latency budget recorded in
[#647](https://github.com/leynos/wireframe/issues/647).

### 2. Commands define the scheduler protocol

The command enum is crate-private, which is what licenses its evolution. The
exact shape may change, but the protocol must cover the following events:

```rust,no_run
Acquire {
    handle_id: u64,
    reply: oneshot::Sender<Result<PooledClientLease<...>, ClientError>>,
}
DeregisterHandle {
    handle_id: u64,
}
```

Capacity release is deliberately absent from the command set; section 3 defines
it as a level-triggered signal outside the mailbox. Shutdown is absent for the
same kind of reason. `close` publishes it on `PoolCore` and drops the pool's
own sender, so the task has two shutdown signals that need no command: a
level-checked `AtomicBool` notified through `tokio::sync::Notify`, and closure
of the mailbox when every public sender is gone. A biased `select!` arm
observes shutdown first, so neither a saturated mailbox nor a long permit race
can delay it. Because the task owns the only receiver, mailbox closure is a
reliable implicit shutdown and needs no acknowledgement message.

The mailbox is unbounded, and its bound is not the memory-safety boundary.
Waiter admission (section 7) caps how many callers can occupy a queue slot, and
`DeregisterHandle` must be sendable without awaiting or failing so a handle's
`Drop` can stay synchronous. A bounded mailbox would either make that send
fallible or reintroduce a sender that waits on the actor, neither of which is
acceptable.

Logical handle IDs may still come from an atomic counter in the public handle
factory so `WireframeClientPool::handle()` remains synchronous. The actor
treats the first acquire for an ID as registration if necessary, and
deregistration remains idempotent. This avoids requiring a synchronous method
to await a registration acknowledgement.

Message ordering is pinned rather than left open: each `PoolHandle` owns its
own clone of the command sender, so the channel's per-sender FIFO guarantee
ensures a handle's `DeregisterHandle` (sent from its `Drop`) is observed after
any acquire command that handle already submitted. Deregistration is
loss-tolerant: `Drop` may only `try_send`, so a discarded `DeregisterHandle`
must degrade to delayed cleanup, not a leak — during grant sweeps the actor
prunes handles whose waiters' reply channels are all closed, and handle
bookkeeping must not grow without bound under handle churn.

### 3. Observe capacity level-triggered, outside the mailbox

An earlier draft routed capacity release through a `CapacityAvailable` command,
but under this ADR's own ownership rules no declared owner could send it: the
lease owns no command sender (section 5), and `PoolCore` must not own one
(section 4). Giving the lease a sender would reintroduce the lease-to-scheduler
back-edge that the current `release_inner` pointer represents and this ADR
removes.

Capacity signalling is therefore level-triggered and lives outside the bounded
command mailbox. A lease drop releases only its `OwnedSemaphorePermit`; the
actor's pending permit race observes released slot-semaphore capacity directly,
and the actor re-checks actual capacity whenever it processes any command or
completes a grant. A missed edge can delay a grant, never prevent one: a
released permit is always eventually observed. This satisfies the idempotency
invariant by construction — a level-triggered check cannot mint an extra permit
— and removes the edge-triggered lost-wakeup failure mode entirely.

### 4. Separate cloneable control from shared slot storage

Avoid a task/root cycle by separating:

- a cloneable `SchedulerHandle` holding an unbounded sender and an
  `Arc<SchedulerStatus>`; the status holds the logical-handle ID counter, the
  lifecycle flag, the per-pool churn counters, and the pool's metric identity.
  It holds no core, no receiver, no waiter queue, and no join handle;
- an `Arc<PoolCore>` containing fixed slot storage and shared
  shutdown/connection resources;
- the scheduler task's receiver and owned scheduler state, with the task
  holding one `Arc<PoolCore>` for its lifetime.

`PoolCore` must not own the command sender if the scheduler task owns
`Arc<PoolCore>`. Dropping the final public sender then closes the mailbox,
allowing the task to exit and release its core reference. Keeping the join
handle only in `WireframeClientPool` keeps that cycle broken as well: the task
cannot reach the handle that would await it.

### 5. Store slots by value and identify them by index

Replace nested slot ownership conceptually shaped as:

```rust,no_run
Arc<[Arc<PoolSlot>]>
```

with:

```rust,no_run
Arc<PoolCore> {
    slots: Box<[PoolSlot]>,
    // ...
}
```

A lease owns:

```rust,no_run
Arc<PoolCore>
slot_index: usize
OwnedSemaphorePermit
```

The core keeps every slot alive for the lease lifetime, so a separate
`Arc<PoolSlot>` is unnecessary.

The `Arc<Semaphore>` inside a slot may remain because `OwnedSemaphorePermit`
genuinely owns semaphore capacity independently of the permit-acquisition
future.

### 6. Race slot permits without per-slot cloning

The requirement is that a grant attempt performs no per-slot `Arc<PoolSlot>`
cloning and no `Vec` allocation per rotation; rotation operates on indices or
an iterator order.

Two compliant implementations exist. Because section 5 retains `Arc<Semaphore>`
per slot, `Semaphore::acquire_owned` already yields `'static` permit futures at
one refcount operation per raced slot, which satisfies the requirement
directly. Alternatively, futures may borrow `PoolCore::slots` through
`FuturesUnordered` or an equivalent scoped collection returning
`(slot_index, OwnedSemaphorePermit)` — noting the real constraint that a
self-referential borrow cannot be stored in the actor's own state and must live
in a loop-scoped binding.

Do not clone every slot merely to default trait-object futures to `'static`.

### 7. Integrate bounded waiter admission

The `max_waiters` portion of
[#550](https://github.com/leynos/wireframe/issues/550) is implemented in the
current scheduler. `ClientPoolConfig::max_waiters` defaults to `64` and clamps
values below one to `1`. Admission prunes cancelled receivers and counts the
requests still queued under either policy. A waiter stays counted from
admission until a permit is actually handed to it; the single outstanding
permit race belongs to the task, so it is not an additional counted waiter and
a parked caller is counted exactly once. A full limit returns the typed
`ClientError::PoolSaturated { limit }` error; it does not recycle a socket.
`ClientError` is now `#[non_exhaustive]`.

The acquire deadline remains scheduler-actor work. The actor must enforce a
configured deadline and return a typed `ClientError::AcquireTimeout` when one
expires. Until then, bounded waiter admission prevents unbounded queue growth
without promising a maximum wait duration.

### 8. Preserve cancellation safety of physical sockets

This ADR does not resolve
[#548](https://github.com/leynos/wireframe/issues/548) by itself. Lease and
checkout operations must retain or strengthen the rule that cancelling an
in-flight operation invalidates or re-synchronizes the physical socket before
reuse.

The scheduler refactor must not treat release of admission capacity as proof
that the socket is clean.

### 9. Make shutdown awaitable

`WireframeClientPool::close` publishes shutdown, drops its sender and core
reference, and awaits the stored `JoinHandle`. Publication is two steps that
cannot block: `SchedulerStatus` is marked closed first, then
`PoolCore::shutdown()` stores the release-acquire flag and calls
`Notify::notify_waiters`. The task's `select!` is biased towards the shutdown
notification, and `PoolCore` checks the flag after registering for the
notification, so a publication racing with the task's entry into `select!` is
still observed. A saturated mailbox cannot deadlock shutdown because no message
needs to be enqueued.

Admission, not mailbox ordering, is the fence. `SchedulerHandle::acquire`
checks the lifecycle before sending, and the task checks it again before
queueing a received `Acquire`, so an acquisition made after close begins is
refused with `ClientError::PoolClosed` instead of occupying a queue slot. The
task then drains every already-queued waiter, closes its receiver, and resolves
any buffered `Acquire` commands with the same error. `PoolClosed` is distinct
from `ClientError::disconnected()`, which reports a transport-level peer close
and wrongly classifies as recyclable; `PoolClosed` reports
`should_recycle_connection() == false` and lets callers programmatically
distinguish "pool closed, retry elsewhere" from a real peer failure.

`close` waits for the actor and queued waiters, not for outstanding leases.
After actor termination by either route — explicit close or mailbox closure
when the final public sender drops — outstanding leases remain valid; their
permit releases require no scheduler observation, which is coherent because
capacity observation is level-triggered (section 3).

### 10. Detect and report scheduler failure

Centralizing scheduler state also centralizes its failure, and removing
`std::sync::Mutex` poison recovery removes the one existing loud panic
tripwire. Actor-termination detection explicitly replaces poison recovery as
the panic-signalling mechanism, and
[#539](https://github.com/leynos/wireframe/issues/539) is resolved in that
direction.

The design requires:

- the scheduler task's `JoinHandle` is retained only by a non-shared close
  owner (for example inside `WireframeClientPool`), never by `PoolCore`: the
  task itself holds `Arc<PoolCore>`, so storing the handle in the shared core
  would blur section 4's cycle-avoidance rule and risk retaining the core;
  panic observation and `SchedulerFailed` reporting flow through that close
  owner, and the close owner's shutdown sequence is: drop the final command
  sender, then await the `JoinHandle` before dropping it, so mailbox closure
  deterministically terminates the actor rather than detaching it;
- abnormal termination maps to a dedicated error — for example
  `ClientError::SchedulerFailed` — distinct from `PoolClosed`, so callers and
  operators can tell a crash from a clean shutdown;
- abnormal termination emits an error-level structured log event carrying the
  pool identity and increments a shared, unlabelled scheduler-failure counter —
  pool identities are unbounded across replacement pools, so they must not
  become metric labels;
- the failure policy is fail-pool-permanently: subsequent acquisitions
  return `SchedulerFailed`, and automatic actor restart is out of scope for
  this ADR.

The implemented detection has two paths. `impl Drop for SchedulerTask` runs
while the task future unwinds; it checks `std::thread::panicking()` and, when
true, publishes `Failed`, increments `wireframe_pool_scheduler_failures_total`,
and logs an error before the receiver and waiter queues are released. Queued
callers therefore observe `SchedulerFailed` rather than `PoolClosed`. The
second path is a non-shutdown error from the permit race: the task marks itself
failed, resolves every queued waiter with the lifecycle error, and closes its
receiver. The lifecycle record lives beside the sender in every handle, so a
caller that reaches a dead mailbox still receives the typed error instead of a
channel error.

## Consequences

### Positive

- Scheduler invariants have one owner and one serial event stream.
- Uncontended lease drop no longer spawns a task.
- Acquisition avoids O(pool-size) slot Arc clones.
- Waiter admission, cancellation, fairness, and shutdown live in one state
  machine.
- `std::sync::Mutex` poison recovery is removed from scheduler state if no
  other caller shares it.
- Loom/state-machine testing can target a command protocol rather than
  incidental lock interleavings.

### Negative

- Every pool owns one long-lived Tokio task and mailbox.
- Acquire events incur channel traffic, and the uncontended path regresses
  unless the fast path or latency budget in section 1 is honoured.
- `Drop` paths can only send non-blocking commands; sections 2 and 3 define
  the loss-tolerant behaviour this forces.
- Splitting pool core and scheduler control introduces more internal types.
- A scheduler actor can become a throughput bottleneck if it performs socket
  I/O rather than only admission bookkeeping.
- The actor is a new single point of failure; section 10 defines its
  detection and failure policy.

## Invariants

The implementation must maintain:

1. At most the configured number of permits is granted per slot.
2. Every granted permit belongs to exactly one live lease until drop.
3. FIFO policy preserves request arrival order among admitted live waiters.
4. Round-robin policy gives each active logical handle turns according to
   the existing contract.
5. Cancelled or deregistered waiters receive no later lease.
6. Shutdown resolves every queued reply and terminates the task. The task
   observes the shutdown notification on a biased `select!` arm and drains what
   is already queued; admission checks the lifecycle flag both in the handle
   and in the task, so an acquisition that arrives after close begins is
   refused before it can occupy a queue slot. The drain and admission test the
   same flag, so neither can mask the other or leave a reply unresolved.
7. No strong-reference cycle keeps the pool alive after all public handles
   are gone.
8. Capacity observation is idempotent and cannot create an extra permit.
9. A dirty/cancelled socket is never made reusable merely because its lease
   was dropped.
10. A released permit is always eventually observed; a lost edge delays a
    grant but never prevents one.
11. Scheduler handle bookkeeping is bounded: a lost `DeregisterHandle`
    degrades to delayed cleanup via grant-sweep pruning, never an unbounded
    leak.

## Rejected shortcuts

- Keeping `PoolSlot` behind `Arc` solely because permit futures were boxed
  as `'static` trait objects.
- Spawning one task per capacity notification with an empty-queue check as
  the final architecture.
- Letting the scheduler actor perform user request/response I/O.
- Using an unbounded mailbox without separately enforcing
  [#550](https://github.com/leynos/wireframe/issues/550)'s waiter admission
  limit.
- Detaching the scheduler task without an explicit shutdown/drain protocol.

## Migration plan

### Phase 1: characterize behaviour

Land the pool baseline/verification issue
([#639](https://github.com/leynos/wireframe/issues/639)) and the
[#593](https://github.com/leynos/wireframe/issues/593) lifecycle and rotation
tests (`src/client/tests/pool_lifecycle.rs`) before changing the scheduler
topology.

### Phase 2: introduce pool core and index-based leases

Remove the nested slot Arc layer while retaining current scheduler behaviour
([#645](https://github.com/leynos/wireframe/issues/645)).

This intermediate step names the separation `PoolCore` and
`PoolSchedulerControl`. The core owns the fixed slots by value and pool-wide
shutdown state. The control retains the existing scheduler and churn counters,
but owns no slots. The public pool and logical handles hold both roots; a lease
holds one core root, its selected slot index, its permit, and a separate
optional control handle for release notification. This leaves the
spawn-on-demand scheduler and permit-race structure in place so their later
changes can be reviewed independently. Both `PoolSchedulerControl` and that
release-notification handle are phase-3 scaffolding: they no longer exist once
the persistent task owns the queues, because the task observes permit release
directly (section 3).

### Phase 3: add actor command protocol

Move waiter queues, fairness, admission, and shutdown state into the long-lived
task ([#647](https://github.com/leynos/wireframe/issues/647)). Keep the public
`PoolHandle`, `PooledClientLease`, and `WireframeClientPool` surfaces
unchanged. Internal compatibility wrappers, if introduced, are scaffolding and
are removed before this ADR flips to Accepted; the implemented slice removes
them in the same change.

### Phase 4: use scoped permit races

Use the fixed slot storage and index-based leases introduced by #645 to remove
the per-slot `Arc<PoolCore>` clones and `'static` boxed futures from permit
acquisition ([#646](https://github.com/leynos/wireframe/issues/646)). Advance
the round-robin cursor once, probe the rotated slots without allocation, then
use `FuturesUnordered` only when every slot is blocked. Each blocked future
borrows its stable `PoolSlot` and registers a FIFO semaphore waiter when
polled. Dropping the stream cancels losing acquisitions and releases any
permits they acquired before the winner was selected.

The immediate probe preserves deterministic start-slot behaviour because
`FuturesUnordered` does not promise poll order. It allocates no storage
proportional to pool size when a probe succeeds. A fully blocked race allocates
one `FuturesUnordered` task node per slot. The single scheduler task holds at
most one active race per pool, and the scheduler keeps its existing fairness
policy.

The scheduler task keeps a local `Arc<PoolCore>` clone for its whole run, and
the loop-scoped pending guard borrows it across `tokio::select!`. The
acquisition can therefore borrow the core while shutdown and mailbox-closure
branches remain active, without a per-race or per-slot core clone and without
storing a self-referential borrow in the task's state.

The race reuses the `rotation_start` and `rotation_indices` helpers from
[#536](https://github.com/leynos/wireframe/issues/536). The iterator exposes
`Clone` so the probe and blocked race share one rotated order after exactly one
cursor advance, without materializing an index collection. The bounded
acquisition metric wrappers introduced alongside those helpers remain around
both immediate and asynchronous selection.

The scheduler and metrics entry points use their respective `mod.rs` files,
following the module layout established by #798. The metrics-disabled pool
build uses the existing `tokio-util` `io` feature. Validation follows the
repository-pinned Rust toolchain and CI action versions; the historical
baseline captures retain the toolchain metadata from their runs.

Blocked races record their starts, terminal outcomes, and durations. A guard
records cancellation when the scheduler drops an unfinished acquisition; the
immediate probe does not create a blocked-race observation. The guard borrows a
monotonic clock: production uses `Instant`, and recorder-backed tests inject a
deterministic clock to verify the duration value.

### Phase 5: integrate existing safety work

Complete or coordinate the following, plus any remaining useful scope from
[#535](https://github.com/leynos/wireframe/issues/535) and
[#539](https://github.com/leynos/wireframe/issues/539):

- [#548](https://github.com/leynos/wireframe/issues/548);
- [#550](https://github.com/leynos/wireframe/issues/550);
- [#593](https://github.com/leynos/wireframe/issues/593).

## Verification

- Uncontended acquire/drop creates no additional scheduler task after pool
  construction; the pool retains exactly one persistent scheduler task.
- Pool task count remains constant under repeated acquisitions.
- Pool sizes greater than one rotate/grant across slots as configured.
- FIFO and round-robin behavioural tests preserve ordering.
- Saturated pools enforce waiter bounds and acquisition timeouts.
- Dropped acquire futures are pruned and do not receive leases.
- Shutdown resolves blocked waiters promptly and the actor terminates. The
  resolution rests on the task's shutdown drain, which is selected ahead of the
  mailbox and the pending permit race. With the drain replaced by a no-op, at
  least one waiter is left unresolved and `shutdown_drains_a_queued_waiter`
  fails rather than passing.
- Waiter admission is exercised in isolation: a handler-level test admits up to
  `max_waiters` requests, refuses the next with `PoolSaturated { limit }`, and
  shows that a cancelled waiter frees its slot before the bound is checked.
- Dropping all public handles without `close` eventually releases the pool
  core, including with the `JoinHandle` held by the non-shared close owner.
- Deterministic current-thread tests manually poll pool permit races to cover
  registration, simultaneous readiness, winner and loser permit ownership,
  outer cancellation, and close. A saturated-core test verifies shutdown
  rejects an acquisition before it queues behind slot waiters. This uses
  Tokio's actual semaphore and scheduler primitives, whose queue registration
  and drop behaviour a downstream Loom build cannot schedule. The Loom suites
  cover push queues and connection-gauge transitions; they do not model the
  client pool.
- Bounded tests enumerate every non-empty readiness set and release order for
  pools of two, three, and four slots. They check winner and loser capacity,
  cancellation after release, shutdown after registration, and cancellation
  after shutdown, using Tokio's actual semaphores.
- A panic injected into the scheduler task surfaces as `SchedulerFailed`
  with the required log event and metric, not as a silent hang or a clean
  `PoolClosed`.
- Filling the mailbox with acquisitions and then dropping leases still
  grants: no lost-wakeup wedge.
- Criterion/allocation benchmarks compare uncontended and contended
  acquire/drop before and after, explicitly naming uncontended single-caller
  acquire/drop latency, where the actor design is most likely to regress
  against the mutex.
- Day-two observability exists: per-pool gauges/counters for queued waiters,
  admission rejections, and scheduler-task liveness, so "is the actor alive and
  is the queue draining?" is answerable without a debugger.

## Outstanding decisions before acceptance

- Whether [#535](https://github.com/leynos/wireframe/issues/535) is closed
  as superseded or retained for smaller transition helpers inside the actor.

The following earlier open questions are now resolved in the text:

- The command mailbox is unbounded, with bounded waiter admission (section 7)
  as the memory boundary and `DeregisterHandle` kept non-blocking (section 2).
- Shutdown is published on `PoolCore` and by mailbox closure, not as a
  command, and `close` awaits the stored `JoinHandle` rather than a separate
  acknowledgement (sections 2 and 9).
- Waiter rejection and timeout errors are named in section 7; command ordering
  across cloned senders is pinned in section 2 (per-handle sender clones);
  [#539](https://github.com/leynos/wireframe/issues/539) is resolved by section
  10, with actor-termination detection replacing poison recovery.

## References

- Epic [#635](https://github.com/leynos/wireframe/issues/635)
- [ADR 011: runtime ownership and task-lifetime boundaries](adr-0011-runtime-ownership-and-task-lifetime-boundaries.md)
- [#535](https://github.com/leynos/wireframe/issues/535)
- [#539](https://github.com/leynos/wireframe/issues/539)
- [#548](https://github.com/leynos/wireframe/issues/548)
- [#550](https://github.com/leynos/wireframe/issues/550)
- [#593](https://github.com/leynos/wireframe/issues/593)

[^1]: [sqlx pool internals](https://github.com/launchbadge/sqlx/blob/main/sqlx-core/src/pool/inner.rs),
    semaphore-gated acquisition with `acquire_timeout` and RAII
    `DecrementSizeGuard` cancel safety.

[^2]: [deadpool](https://docs.rs/deadpool/latest/deadpool/), which performs
    no background actions and admits callers through a semaphore.

[^3]: [bb8](https://docs.rs/bb8/latest/bb8/), lock-based pooling with a
    configurable `QueueStrategy`.

[^4]: Alice Ryhl,
    [Actors with Tokio](https://ryhl.io/blog/actors-with-tokio/).

## Acceptance and implementation outcome (2026-11-26)

### Status and decision-maker

- **Status:** Accepted.
- **Acceptance date:** 2026-11-26.
- **Decision-maker:** the Wireframe maintainer (`leynos`), owner of Epic
  [#635](https://github.com/leynos/wireframe/issues/635), acting on the
  implementation review recorded by
  [#649](https://github.com/leynos/wireframe/issues/649).
- **Sign-off:** the maintainer's publication instruction in issue #649 and
  PR [#946](https://github.com/leynos/wireframe/pull/946). The maintainer
  authored the publishing branch, so no separate GitHub review submission
  records it.
- **Accepted architecture:** Option B. One persistent scheduler task per pool
  owns the waiter queues, fairness rotation, admission, and shutdown state;
  slots are stored by value in `PoolCore` and leases identify them by index.

### Resolved outstanding decisions

- **[#535](https://github.com/leynos/wireframe/issues/535) is closed as
  completed** (PR [#694](https://github.com/leynos/wireframe/pull/694)). Its
  transition helpers were the right simplification of the mutex-based
  scheduler, and the persistent actor subsequently subsumed them: the actor's
  command handlers are now the only transition surface, so no smaller helper
  remains to retain. Nothing from #535 is rejected; its scope is finished.
- **The command mailbox is unbounded**, and `DeregisterHandle` uses the same
  non-blocking `send` as `Acquire`. A send can fail only when the actor is
  gone, at which point there is no scheduler state left to clean up. The
  loss-tolerant delayed-cleanup path described during design is therefore not
  needed and was not implemented. Logical handle registration is lazy on the
  first acquisition for an identifier, and deregistration is idempotent.
- **Pruning scope is the policy queues, not the handle registry.**
  `prune_cancelled_waiters` retains live senders in the FIFO queue and in each
  per-handle queue; it does not scan registered handles that have no queued
  request. Admission checks the bound after pruning, so a cancelled waiter
  frees its place for a live one. Waiter selection also skips cancelled senders
  and requests from deregistered handles, so a permit is never sent to a
  receiver nobody owns.
- **Capacity release is level-triggered.** A lease drop releases only its
  `OwnedSemaphorePermit`; the actor's single pending race observes the released
  capacity, and the actor re-runs its inline sweep after every command. There
  is no release command, no per-release task, and no lease-held sender.

### Implemented topology

- `WireframeClientPool` owns the `Arc<PoolCore>` root, the cloneable
  `SchedulerHandle`, and the scheduler `JoinHandle`.
- `PoolCore` owns the fixed `Box<[PoolSlot]>` storage and the pool-wide
  shutdown flag and notification. Each slot keeps an `Arc<Semaphore>` because an
  `OwnedSemaphorePermit` genuinely owns capacity independently of the
  acquisition future.
- `SchedulerHandle` owns only an unbounded command sender and an
  `Arc<SchedulerStatus>`. The status holds the logical-handle counter, the
  lifecycle, the per-pool churn counters, and the pool identity. It holds no
  core, receiver, waiter queue, or join handle, so no strong cycle retains the
  pool.
- `SchedulerTask` owns the receiver, the fairness queues, the fairness policy,
  admission state, and one loop-scoped pending permit race. It holds one
  `Arc<PoolCore>` for its lifetime. The race borrows that local clone, so the
  task stores no self-referential borrow and no servicing flag exists to be
  left set.

### Acquisition path and measured latency

Every acquisition is a mailbox command, including the uncontended case. The
design considered a caller-side `try_acquire_permit` fast path that bypassed
the actor and chose against it, because admission and fairness must stay with
one owner. The actor handles the command by running an inline grant sweep over
the rotated slots; a request still queued after that sweep waits for the
blocked race or a later release. The latency cost of that choice is recorded in
[#639](https://github.com/leynos/wireframe/issues/639)
rather than bounded by a numeric target, because
[#647](https://github.com/leynos/wireframe/issues/647) did not set one. The
final capture is recorded in
[Runtime-ownership baselines](../runtime-ownership-baselines.md#final-runtime-ownership-capture-2026-11-26),
including the machine and load caveats that apply to its timings. It measures
a 256-acquisition uncontended burst at 3.2001 ms after the actor against 151.94
µs before it, or about 12.5 µs per acquisition against 0.59 µs: a roughly 21×
observed difference on the single-caller path. The captures use different
toolchains and shared-host loads, so the size and cause are recorded as
observations, not as a controlled regression measurement. Contended bursts
improved at the same time, completing 20 of 20 attempts at every measured size
while the before capture still lost bursts to the spurious disconnect, and
reporting zero scheduler spawns per run. The trade is visible in both
directions and is not described as neutral.
[#945](https://github.com/leynos/wireframe/issues/945) carries the follow-up: a
future change should restore a caller-side fast path or state and meet a
latency budget.

### Shutdown and drop semantics

- `close(self).await` marks the shared lifecycle closed, publishes shutdown on
  `PoolCore`, drops the pool's sender and core reference, and awaits the
  scheduler `JoinHandle`. Queued and later acquisitions resolve with
  `ClientError::PoolClosed`. A task join error is logged; abnormal termination
  detected inside the task publishes `SchedulerFailed` and increments
  `wireframe_pool_scheduler_failures_total`.
- Dropping every public pool and handle reference without `close()` closes the
  mailbox, which is the implicit shutdown signal. The actor observes the closed
  mailbox and exits, releasing its core reference; every live waiter
  necessarily went with the sender that owned it, so no reply is stranded. A
  final sender drop is not an error.
- Neither path revokes an outstanding lease. A lease keeps the core and its
  slots alive until it is dropped, and its permit release needs no scheduler
  observation because capacity is level-triggered.

### Cancellation and dirty sockets

The [#548](https://github.com/leynos/wireframe/issues/548) socket-safety
invariant is implemented and preserved. A pooled socket is armed as broken when
checked out; a completed operation disarms it, while a future dropped in flight
leaves it armed, so its `SlotConnection` marks the socket broken and clears the
lease's pending-response count. A lease dropped with an unread split-phase
response discards the next checkout instead. The scheduler never treats the
release of admission capacity as proof that a socket is clean.

The retained-lease coverage added under #649 found a separate **liveness** gap
that does not contradict the socket invariant. Cancelling a whole-request
`call` (or a `send`), or cancelling a call blocked in `slot.checkout`, leaves
the slot's protocol-gate permit stored in the lease's own
`pending_response_permit` mutex, because `finish_protocol_permit` runs only on
completion. The next operation on that lease sees no pending response, asks the
slot for the protocol gate again, and waits on capacity the lease already
holds; other leases on the same slot block behind it until the lease is
dropped. The four existing cancellation tests pass, and the two new cases that
reproduce the self-wait were withheld from this change rather than committed as
failing tests. The reproduction, `lease.rs`/`slot.rs` analysis, and two
suggested fix shapes are recorded in
[#943](https://github.com/leynos/wireframe/issues/943).

### Corrections and annotations

- The design text says admission "visits every queued waiter and every
  registered handle". The implemented pruning visits the policy queues only, as
  recorded above; handle bookkeeping is removed by `DeregisterHandle`, which is
  delivered whenever the actor is alive.
- The design text refers to a discarded `DeregisterHandle` degrading to delayed
  cleanup. The implemented mailbox is unbounded and the send is non-blocking,
  so a discard means the actor is already gone; no cleanup remains.
- The phase-2 `PoolSchedulerControl` and the lease's release-notification
  handle were scaffolding and no longer exist, as the migration plan required.
- `wireframe_pool_acquisitions_total`'s `mode="immediate"` label names the
  actor's inline grant sweep, not a caller-side synchronous path. The users'
  guide and the metric rustdoc now say so.

### Deferred follow-up

- **Acquisition deadline.** `ClientError::AcquireTimeout` and a configured
  maximum wait are still outstanding. Bounded waiter admission limits queue
  growth but does not bound how long an admitted caller waits.
- **Pool telemetry.** Per-pool gauges or counters for queued waiters,
  admission rejections, and scheduler-task liveness are not implemented. The
  existing metrics cover acquisitions, permit races, discards, and scheduler
  failures, so "is the actor alive and is the queue draining?" is not yet
  answerable from metrics alone.
- **Loom pool model.** The Loom suites cover push queues and connection-gauge
  transitions; they do not model the client pool. Deterministic current-thread
  tests and bounded enumeration cover the implemented race, but a scheduler
  state-machine model remains future work.
- **Retained-lease protocol-gate self-wait.**
  [#943](https://github.com/leynos/wireframe/issues/943) carries the
  reproduction and fix direction. It is a liveness gap distinct from #548's
  socket-safety invariant.
- **Uncontended acquisition latency.**
  [#945](https://github.com/leynos/wireframe/issues/945) records the measured
  difference and the fast-path or latency-budget options. This is a performance
  follow-up, not a correctness gap.

### Public API and semver consequences

- `ClientError` is `#[non_exhaustive]` and gains `PoolSaturated { limit }`,
  `PoolClosed`, and `SchedulerFailed`. Downstream exhaustive matches need a
  wildcard arm; `PoolClosed` and `SchedulerFailed` report
  `should_recycle_connection() == false`.
- `ClientPoolConfig::max_waiters` is additive, defaults to `64`, and clamps
  values below one to `1`.
- `WireframeClientPool::close(self).await` and the awaitable scheduler
  lifetime are behaviour changes in 0.4.0: a queued acquisition resolves with a
  typed error, and a lease is not revoked.
- The public `WireframeClientPool`, `PoolHandle`, and `PooledClientLease`
  method signatures are otherwise unchanged.
- `PoolTaskChurnObserver` is exported for tests, and
  `selected_slot_index()` is crate-visible under `cfg(test)` or
  `feature = "test-support"`. Neither is part of the stable API promise.

### Issue dispositions

| Issue                                                                                             | Final disposition                                                                                                                                                   | Evidence                                                                                                                                                                                                                                                                                                                                                                               |
| ------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| [#535](https://github.com/leynos/wireframe/issues/535), simplify waiter state transitions         | Completed (closed 2026-10-11, PR [#694](https://github.com/leynos/wireframe/pull/694)); subsumed by the persistent actor                                            | The actor's command handlers are the single transition surface; no separate helper remains                                                                                                                                                                                                                                                                                             |
| [#539](https://github.com/leynos/wireframe/issues/539), pool poison-recovery integration          | Completed (closed 2026-10-18, PR [#695](https://github.com/leynos/wireframe/pull/695)); then superseded                                                             | [#647](https://github.com/leynos/wireframe/issues/647) removed `std::sync::Mutex` from scheduler state, so poison recovery no longer applies. Abnormal task termination now reports `SchedulerFailed`, logs the pool identity, and increments `wireframe_pool_scheduler_failures_total`                                                                                                |
| [#548](https://github.com/leynos/wireframe/issues/548), cancelled operations return dirty sockets | Completed (closed 2026-10-19, PR [#764](https://github.com/leynos/wireframe/pull/764)); invariant preserved by [#647](https://github.com/leynos/wireframe/pull/846) | Armed checkout guard plus pending-response discard; `src/client/pool/lease_tests.rs` covers a cancelled in-flight call, a cancelled blocked receive checkout, an idle timeout with a pending reply, and a dropped lease with an unread reply. The retained-lease self-wait found under #649 is a distinct liveness gap filed as [#943](https://github.com/leynos/wireframe/issues/943) |
| [#550](https://github.com/leynos/wireframe/issues/550), unbounded blocked waiters                 | Completed (closed 2026-10-16, PR [#765](https://github.com/leynos/wireframe/pull/765))                                                                              | `max_waiters` (default 64, clamped to 1) and `ClientError::PoolSaturated { limit }`; cancelled waiters are pruned before the bound check. The acquisition deadline remains deferred                                                                                                                                                                                                    |
| [#593](https://github.com/leynos/wireframe/issues/593), pool lifecycle and rotation mutants       | Completed (closed 2026-10-20, PR [#776](https://github.com/leynos/wireframe/pull/776))                                                                              | `src/client/tests/pool_lifecycle.rs` covers shutdown refusal, queued-waiter drain, and round-robin rotation across configured slots. The `has_waiters` interleaving survivor is retired because [#647](https://github.com/leynos/wireframe/issues/647) removed that state                                                                                                              |

## Amendment (2026-12-04): caller-side immediate grant (#945)

This amendment supersedes three earlier statements without changing the
accepted ownership model:

- the claim in "Acquisition path and measured latency" that every acquisition
  is a mailbox command, including the uncontended case;
- the claim in "Resolved outstanding decisions" that the actor re-runs its
  inline sweep "after every command" (it sweeps after each `Acquire` command
  and after each permit-race completion; `DeregisterHandle` does not sweep);
- the deferral of uncontended acquisition latency in "Deferred follow-up",
  which [#945](https://github.com/leynos/wireframe/issues/945) now resolves.

Option B remains accepted. One scheduler task per pool still owns the waiter
queues, fairness rotation, admission limit, permit race, and shutdown. The
change restores the caller-side fast path that section 1 permitted, on terms
that preserve those invariants.

### Decision

`PoolHandle::acquire` probes the pool's rotated slot permits from the calling
task before it sends a command. A grant is made only when the scheduler
lifecycle is `Running`, `PoolCore` has not published shutdown, and no
actor-routed acquisition is pending, both before the probe and again after a
permit is taken. If any condition changed, the permit is dropped and the caller
uses the unchanged mailbox path, which still performs registration, admission,
queueing, and the permit race.

### Pending gate and linearization

`SchedulerStatus` gains a sequentially consistent pending-acquisition counter
and a guard that increments it before the slow path's lifecycle check and
mailbox send, then decrements it when the reply arrives, the send fails, or the
acquisition future is dropped. The post-probe read is the fast path's
linearization point. A grant that passes it is ordered before any actor-routed
acquisition whose increment follows it; a concurrent pending increment is
ordered before the re-check and takes priority. This is why a fast grant cannot
overtake a queued waiter, and why cancellation releases the gate without any
acknowledgement message.

A probe that holds a permit while another caller enqueues can make that caller
record a `capacity_waits` increment and can park the actor's permit race. The
rejected probe drops its permit, which wakes the race and serves the queued
caller first, so the cost is a delay rather than a lost permit or a bypassed
waiter. The metric label `mode="immediate"` now names both the caller's probe
and the actor's inline sweep; it never named an actor-only path.

### Ownership and lifetime

`PoolHandle` keeps an `Arc<PoolCore>` beside its scheduler handle. The core
owns the fixed slots and the shutdown flag but no handle, sender, or queue, so
the reference creates no cycle. A handle's effective lifetime is unchanged: it
already kept the slots alive through the scheduler task's core reference.
`PoolHandle::drop` sends `DeregisterHandle` only when the handle has sent at
least one `Acquire`, so a handle that only ever used the fast path performs no
actor-side registration or deregistration. A handle that falls back once sets
the flag before sending, so cancellation after the send still removes its
bookkeeping.

### Fairness and benchmark evidence

Slot rotation still chooses the first physical slot to probe. Handle fairness
still orders waiters by the configured FIFO or round-robin policy when they are
queued. The fast path is available only while no acquisition is pending, so it
cannot take a turn from a waiting handle and does not need to enter the
rotation.

A `test-support`-gated `PoolAcquisitionStrategy` selector runs the actor-only
and caller-fast-path routes in one benchmark binary, on one runtime and host,
with the selected route in the criterion label. The dated capture in
[Runtime-ownership baselines](../runtime-ownership-baselines.md#caller-fast-path-capture-2026-12-04)
records the same-binary comparison: uncontended acquisition, contended FIFO
and round-robin success counts, immediate grants, scheduler spawns, and
capacity waits. The fast path measured 0.122-0.133 µs per uncontended
acquisition against 11.23-12.13 µs for the actor-only arm (84.6×-99.2×), and
both arms completed 20 of 20 contended bursts at every measured size with zero
scheduler spawns.

### Issue disposition

- [#945](https://github.com/leynos/wireframe/issues/945) is resolved by this
  amendment and the implementation it records. The uncontended regression is
  measured with a same-binary before/after run rather than against the earlier
  cross-toolchain capture.

### Addendum (2026-12-05): #827 retained-lease permit fix

The liveness gap recorded above is fixed for
[#827](https://github.com/leynos/wireframe/issues/827). `ProtocolPermitGuard`
releases the lease's stored protocol permit when a cancelled operation leaves
no reply pending; a blocked checkout cancelled while a split-phase reply is
still pending keeps its reservation, and `admit_operation` reuses a stored
permit when no reply is pending. The regressions are
`cancelled_checked_out_call_allows_same_lease_to_progress`,
`cancelled_checked_out_call_allows_second_lease_to_progress`, and
`checkout_cancellation_without_pending_response_releases_protocol_permit` in
`src/client/pool/lease_cancellation_tests.rs`, plus the `client_pool.feature`
scenario "Client pool recovers a retained lease after cancellation".

**Follow-up status (2026-12-05):** the deferred #943 self-wait follow-up is
closed by the #827 fix recorded in this addendum; see
[#943](https://github.com/leynos/wireframe/issues/943) and
[#827](https://github.com/leynos/wireframe/issues/827).

**Follow-up status (2026-12-16):** #943's own reproductions are now covered.
`cancelled_checked_out_call_allows_same_lease_to_progress` is a table over the
follow-up operation, a whole-request `call` or a split-phase `send`, and it now
builds its pool at `max_in_flight_per_socket(1)`, the single-flight
configuration the issue reports, rather than only at the two-caller limit. Each
row asserts the cancelled socket was discarded and replaced, keeping the
socket-safety invariant recorded under #548. The complementary reservation case
stays in `checkout_cancellation_keeps_pending_protocol_reservation` in
`src/client/pool/lease_tests.rs`.

### Addendum (2026-12-06): weak core reference and review-fix verification

This addendum supersedes the ownership and lifetime paragraph of the 2026-12-04
amendment. `PoolHandle` now keeps a `Weak<PoolCore>` beside its scheduler
handle and upgrades it for one probe. The upgraded reference lives only for
that attempt and is moved into a successful lease, so it creates no cycle.
While the pool is open, the pool owner or the scheduler task holds the core
strongly; after `close()` both are gone, so an idle handle cannot keep the core
or its sockets alive. A lease still holds the core strongly for as long as it
exists.

The contended burst harness also keeps its contenders in a record outside the
burst future. When the outer timeout drops the future, every contender is
aborted and awaited before the timeout is reported, and a live/completed
witness proves the cleanup before the next sample.

The same-binary comparison was re-run at the review-fix head `7d2b5efd`: the
fast path measured 0.154–0.261 µs per uncontended acquisition against
11.74–17.93 µs for the actor-only arm (44.9×–98.5×) under a one-minute load
average of 35.82, with a lower-load corroborating run at 0.129–0.148 µs and
86.9×–104.0×. Both arms completed 20 of 20 contended bursts at every measured
workload with zero scheduler spawns. See
[Runtime-ownership baselines](../runtime-ownership-baselines.md#review-fix-verification-capture-2026-12-06).
