# RFC 0007: Budgets, scheduling and assembly

- Status: proposed
- Scope: bound native frames, retained representations, logical assembly,
  admitted work, and queued output across connections and streams.
- Depends on: RFCs 0003 and 0006. RFC 0004 consumes these limits in the session
  driver. Contract co-design does not require completed framing machinery.

## Problem

Wire bytes, decoded bytes, assembled messages, decompressed data, and queued
responses are distinct resource dimensions. One global maximum cannot express
native continuation. In multiplexed sessions, one exhausted channel should not
necessarily block control work or an independent channel. Magitek additionally
requires structural JSON limits, bounded waiters and workers, charged
consumer-held events, and shared-host accounting that survives connection
closure and replacement.

## Contract

Expose reusable typed reservation primitives with finite shared-host,
connection-generation, optional logical-key, and stage scopes. Validate a
complete immutable policy before admitting a connection. Acquire a resource
before allocating, retaining, enqueueing, registering, or starting the work it
authorizes. Every reservation has one terminal release; release follows actual
ownership, not merely dequeue, logical completion, cancellation, or close. RFC
0004 supplies the connection and output lifecycle.

Adapters own protocol keys, correlation, fragment identifiers, duplicate
policy, rollover, acknowledgements, and semantic timeout choices. Core enforces
the selected accounting, deadline, and scheduling contracts without
ACP-specific fields. A finite adapter-defined resource-class vocabulary can
express decoded nodes or other typed units; it must declare units, limits,
enforcement points, and bounded diagnostics at construction. Peer-provided
class names or an unbounded dynamic class registry are not allowed. These APIs
must work without message assembly, a default envelope, or the server router.

## Resource dimensions and policy validation

A bounded profile must express these dimensions independently where applicable:

| Dimension                | Required bound and ownership                                                                                                                |
| ------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------- |
| Wire frames              | Separate inbound/outbound encoded limits and framing overhead; aggregate receive/egress item and byte capacity.                             |
| Retained representations | Backing allocation capacity for wire, decoded, assembled, decompressed, and temporary encoded data; shared allocations remain charged once. |
| Structural complexity    | Per-frame depth/node limits, aggregate retained nodes, identifiers, metadata, and per-frame action count.                                   |
| Work and admission       | Queued and running handler/CPU jobs, pending requests in each direction, parked responders, waiting producers, and reorder entries.         |
| Protocol populations     | Active streams, routes, and validated/unvalidated peer entries, with both count and retained-state bytes charged before insertion.          |
| Consumer ownership       | Queued and issued leases, including empty/null events; bytes, nodes, and lifetime item permits survive dequeue and close.                   |
| Protected capacity       | Finite control responses, cancellation obligations, and capped terminal-status storage inside enclosing host/connection budgets.            |
| Generations              | Live and closed-but-retained connection generations, including their bounded state and outstanding obligations.                             |

_Table 1: Independently bounded resource dimensions._

Required limits and deadlines are finite positive values, not zero, absent
unlimited defaults, or sentinel maxima. Disabled optional capabilities must
reject use explicitly. Use checked arithmetic to validate child/parent limits,
maximum frame plus delimiter/header storage, ordinary capacity after protected
reserves, and aggregate reserves across the admitted connection count. Invalid
policy fails construction rather than being silently clamped.

Adapters declare how many response and cancellation obligations each admitted
operation can create. Validate enough protected slots and bytes for the
selected concurrency profile, while leaving ordinary traffic capacity. Validate
the largest bounded control envelope with the actual encoder, including
identifier escaping and delimiter bytes. A sum of plausible integers alone does
not prove that the reserved response fits. Bound extension/context data and
both queued and running jobs; a byte cap cannot bound populations of zero-byte
objects. Message assembly partly realizes this: it combines a
concurrent-assembly count cap with a fixed per-entry charge, so a population of
empty partials meets a bound (see
[ADR 0021](../adrs/adr-0021-bound-concurrent-message-assemblies.md)).

## Reservations, transfer, and retirement

Acquire a multi-scope, multi-resource reservation atomically or roll back
before waiting. Never hold one budget's lock or partial permit while awaiting
another. The default non-waiting submission form rejects pressure immediately.
An explicit waiting form bounds waiter count and waiting time; it must not
capture unlimited producer payloads in hidden waiting futures. Caller-retained
input before admission is an explicit exclusion, not unobserved library-owned
memory.

Ownership guards or an equivalent ledger must support movement, splitting,
sharing, and destination transfer without an uncharged interval. A stage change
moves its occupancy charge but retains the enclosing allocation charge. Shared
immutable backing storage stays charged once until its last accountable owner
releases it; every new copy or growing allocation requires additional capacity
before allocation. Count retained capacity, not only slice length, and keep
item/node charges for outstanding views. Public owning handles retain their
charge; borrowed byte slices must not expose uncharged owning `Bytes` clones
that can outlive the guard. Enforced paths expose no unmetered sender or raw
connection escape hatch. A destination transfer reserves capacity before
committing ownership; cancellation before commit returns or retains the source,
and after commit the destination owns release. Do not count a move as a new
allocation or omit a temporarily live copy.

An event lease keeps its lifetime item permit, bytes, and nodes when yielded.
Consumers may explicitly transfer it to a bounded sink. Copying a borrowed view
into host-owned storage is outside the library ledger and does not release the
source. Closing a logical key discards owned queues/assembly and cancels its
work without revoking issued leases or cancelling unrelated keys. A completed
assembly transfers its payload charge to the next owner rather than freeing it
while the assembled value still exists.

Fence admission at close, but retain charges for issued leases, live workers,
reply contexts, and other outstanding ownership. A generation retires only when
these obligations and its retained state disappear. Its connection-count permit
remains held until retirement, including for empty events; replacement uses the
same shared budget and cannot reset the old account. Deadlines report
outstanding cleanup rather than falsely reclaiming a non-pre-emptible worker.
Bound retired-ID diagnostics instead of accumulating permanent tombstones.

Parsing and decompression reserve a conservative expansion envelope or use
budget-aware allocation before materialization. Framework checks alone cannot
meter arbitrary callback allocations or hidden SDK queues. Qualifying a bounded
adapter requires an ownership map across those handoffs and either enforcement
or explicit exclusions. Ledger limits do not promise a process resident-memory
ceiling: allocator metadata, stacks, kernel buffers, and independent host
copies require separately documented measurement or host limits.

## Scheduling, reserves, and deadlines

Reserve protected control and terminal capacity at connection admission against
the shared budget. Ordinary data cannot borrow it. Before starting a reverse
request handler, reserve its response obligation. If its full reply cannot
obtain ordinary data capacity, it may use a bounded policy-approved refusal; if
that cannot progress, terminate with the original pressure cause. Status
visibility must not depend on draining ordinary event leases.

Scheduler readiness means both transport writable and protocol policy allows
sending; transport readiness does not grant AMQP-like credit. Control capacity
is finite and rate-limited. FIFO ordering applies within declared ordered
lanes; fair service across ready lanes and connections uses finite work batches
and documented service bounds. A profile may require round-robin scheduling
across host-driven connections. State the executor-service assumptions and test
quiet connections under noisy peers. Reserved control cannot bypass unread
bytes or a partial write on one ordered transport.

Deadline classes separately cover admission waiting, initialization, ordinary
request/response work, partial-frame assembly, decoder queue/execution, write
queue/transmission, handler work, permission waits, drain, and close. Expose
monotonic clock injection and document start points. The admission timer starts
at the first blocked handoff; partial framing starts at the first byte;
processing starts at job admission; writing starts at queue admission. Trickle
input and queue handoffs do not reset these deadlines. Long application work,
such as an ACP prompt or a human permission decision, must not inherit an
unrelated short request timer. Expiry is local evidence, not proof of peer
cancellation or process exit.

Inactivity is a separate deadline class, and the only one in this list that is
re-armed. It starts when the connection starts. The adapter or application
re-arms it, either by selecting which occurrences count as activity — a
completed logical message, or any decoded frame — or by re-arming it directly
through a handle; the session never treats raw byte arrival as activity. The
session owns the clock and cancellation, selects on the expiry, and delivers it
on the connection's own task, where the adapter chooses the outcome: write a
frame, change state, re-arm, disarm, or close. No timeout value is prescribed.
[ADR 027](../adrs/adr-0027-per-connection-inactivity-deadline.md) records the
shipped form of this class.

Adapters may opt into replacing stale snapshots before publication. An already
accepted but still-unpublished replaceable frame may be superseded exactly once
under an atomic reservation exchange; account for any overlapping old/new
allocations. Never rewrite a publication-attempted or partially written frame.
Reliable output and ACP history events are not replaceable snapshots. Terminal
failure, incomplete delivery, and suppressed diagnostic counts remain explicit.

## Alternatives

One global queue causes head-of-line blocking. Unlimited per-channel queues
create unbounded memory risk. Bounded per-key scheduling with reserved control
capacity keeps policy explicit and resource ownership generic. A growing list
of protocol-named limit fields would duplicate adapters in core; typed finite
resource classes plus validated profiles provide the required expressiveness.

## Acceptance

Generate acquire, rollback, move, copy, share, transfer, supersession, timeout,
and cancellation traces with `proptest`. Assert conservation, bounded peak
usage, and exactly-once final release, including failed destination transfers,
shared backing slices, empty leases, and workers that outlive close. Repeated
connection replacement cannot hide retained generations or structural nodes.
Use a bounded model connected to production reservation/publication transitions
for the small ownership state machine; state fairness assumptions separately.

Test SQL streams, IEC/DNP3 segmentation, AMQP credit, UDP fragments, and the
mandatory RFC 0008 ACP toy. Saturate input, output, event, waiter, and worker
budgets together. A quiet ready connection progresses under declared service
conditions or receives an explicit scoped failure; pressure must not fabricate
successful lossless delivery. Verify protected terminal visibility with event
consumption stopped and measure retained-after-close usage separately.

### Markerless assembly fixture

Include a fixture protocol whose frames carry only a protocol key, declared
total body length, this part's body length, and the body. There is no
first/continuation marker or last flag. The adapter parses the header and uses
connection-local assembly state: an eligible key without a live assembly starts
a series; a live key continues it. The adapter declares completion only when
accumulated body length equals the declared total. It must not re-encode a
synthetic classification header into each payload for the core assembler to
parse.

The harness presents each intended part exactly once and in source order for
its key; parts for different keys may interleave. Any retransmissions are
hidden below the adapter. The frame header has no part identity, so the fixture
does not claim that the adapter detects replay.

For this fixture, each new message has a connection-unique protocol key. The
first accepted part binds that key to its declared total for the connection's
lifetime. Completion, terminal rejection, or expiry of an admitted series
retires its key. The adapter rejects later frames for that key without creating
an assembly. Admission rejection before any part is accepted creates no
binding. A changed total on continuation is a terminal rejection. Cover two
messages declaring four bytes each: `ab` expires under the first key, freeing
its wireframe assembly slot while retaining the adapter key binding. A distinct
eligible key can use the freed slot. Late `cd` for the expired key is rejected
without an assembly, budget charge, or slot; `ef` under the second key remains
incomplete and expires independently. Assert that neither series completes and
their accounting stays separate. This is the fixture adapter's key-lifetime
contract, not a core tombstone or key-generation mechanism.

Use fixed-width keys and totals in this fixture and bound its adapter to eight
retained key bindings per connection, including live, completed, rejected, and
expired series. Once all eight are bound, reject an unseen key without
allocating a binding, assembly, budget charge, or concurrent slot; existing
eligible keys remain usable. Do not evict bindings during the connection;
release them at connection teardown. Exercise seven completed keys and one live
key, then reject a ninth key and complete the live series normally. Assert that
the binding count never exceeds eight and returns to zero at teardown. This
fixed adapter identity-history limit is independent of wireframe's
concurrent-assembly cap and assembly byte budgets.

Apply the exact-completion and authoritative-total policy in
[ADR 0015](../adrs/adr-0015-declared-total-body-length-is-authoritative.md),
rejecting overshoot and additionally rejecting a changed declared total on
continuation and zero-length parts. Include distinct fixture cases for each
rejection. These terminal failures release that series' partial and occupied
assembly slot; later frames cannot replace the original total, and overshoot
cannot complete a message. After rejecting a changed total of five for a key
bound to four, send another frame for that key declaring five. Assert that the
retired key remains rejected, no assembly or completion is produced, and no
assembly budget or slot is acquired. Also reject a frame for a completed key.
Keep these retirement cases separate from the expiry case above. This
fixture-specific terminal policy does not change the shipped handling of a
continuation whose header length disagrees with its payload; that error
currently retains the partial.

The fixture must cover two interleaved keys that each complete at exactly the
declared length; rejection of overshoot; an incomplete series that remains
pending until expiry; concurrent-cap exhaustion and slot reuse after
completion, rejection, and expiry; and byte-budget rejection for one key
without changing the other key's assembly. Inject monotonic time from the first
fragment and expire at `age >= timeout`. Verify which wireframe account and
slot is reclaimed on completion, rejection, and expiry. For a buffered partial,
the shipped state charges retained payload and metadata plus 64 bytes of entry
overhead against both the per-connection and in-flight assembly budgets. On
completion or a terminal rejection, it removes that partial and releases that
charge, cap slot, and deadline record; expiry does the same. A rejected new
series charges nothing. A terminal continuation rejection removes only the
offending series, leaving the other interleaved key and its account unchanged.
Streaming partials count toward the concurrent cap and deadline index, but
retain no payload and incur no aggregate assembly byte charge; the route's
streaming body queue has its own lifecycle. Successful stream completion,
terminal rejection, and expiry each remove the partial's cap slot and deadline
record. The proposed kernel's ownership-following payload-charge transfer
remains a separate RFC 0007 contract. The fixture pins the current accounting
baseline and does not require that transfer as an interim capability.

Exercise both buffered assembly and a streaming route. The streaming route
receives each body chunk as its frame is accepted, without waiting for message
completion. Add streaming cases for exact completion, each terminal
continuation rejection, and expiry after an accepted chunk. Assert that exact
completion produces a normal end, while a rejected or expired live series
delivers an explicit terminal failure distinguishable from normal completion.
An expired stream stays closed: later frames for its retired key produce no
chunks or normal completion on that route. The route must not receive the
rejected frame's body as an accepted chunk.

Wireframe enforces byte budgets, concurrent cap, and expiry; the adapter owns
only the protocol key and completion rule. Store golden bytes in the
[RFC 0008 harness](rfc-0008-external-adapter-conformance-harness.md); RFC 0008
owns the detailed conformance matrix.

Add property-based tests, using `proptest`, for the markerless fixture's
key-lifetime and accounting invariants. Generate interleaved sequences of parts
over arbitrary keys, totals, and part lengths. Assert these properties after
every step:

- the binding count never exceeds eight and returns to zero at teardown;
- a retired key produces no assembly, budget charge, or concurrent slot;
- the accounting for each key stays separate from the others;
- a streamed body chunk is never a rejected frame body.

Keep the enumerated cases in this section as named conformance examples. The
fixture state machine belongs to the external adapter, not to shipped workspace
Rust, so the example table and these property tests suffice; a bounded model
check such as `kani` applies only if that state machine is later implemented in
Rust.

## Staging and open decisions

Start with policy validation and accounting/retirement invariants, then
integrate framing and one session before independent lanes and the ACP toy.
Choose owned guards or a ledger after checking cross-task and
destination-transfer semantics. Risks include inaccurate adapter size
estimates, hidden allocation, and excessive reservation granularity. Expose
bounded snapshots for occupancy, lifetime ownership, oldest waiter/work/write
age, and cleanup. Use fixed metric labels; format/export diagnostics outside
the session driver.

RFC 0007 extends proposed ADR 002. Its additive API and mandatory legacy
envelope compatibility do not constrain this pre-1.0 redesign. ADR 002 remains
proposed until a later decision records adoption. Replace interpretations of
`MAX_FRAME_LENGTH` as a universal message or memory limit. Reconcile existing
assembly/queue docs and retain useful APIs only when they satisfy the stronger
ownership contract. A separately packaged accounting crate is not required.

The shipped `MessageAssembler::parse_frame_header` hook still receives only
envelope payload bytes through a shared assembler, so it cannot use live
connection assembly state to classify markerless fragments.
[ADR 0025](../adrs/adr-0025-defer-stateful-message-assembler-classification.md)
records the decision to defer a public extension until this RFC defines that
boundary; the fixture above is the proposed acceptance target, not shipped
behaviour. The codec-side series tracker remains the interim adapter
workaround. Byte budgets, the concurrent cap, and expiry remain in core, as
also scoped by [#1019](https://github.com/leynos/wireframe/issues/1019).
