# Architectural decision record (ADR) 034: native protocol adapter boundary

## Status

Accepted on 2026-12-27. The decision adopts the native adapter boundary with
the shared connection lifecycle.

## Date

2026-12-24.

## Context and problem statement

Wireframe's runtime is built around the envelope path: a frame is decoded by a
`FrameCodec`, the payload is deserialized into an `Envelope` by a `Serializer`,
matched to a route by a numeric identifier, and replied to with a newly built
envelope. Protocols such as Modbus TCP and Hotline do not fit that shape. Their
transaction identifiers live in a header the application must echo but never
interpret as a route, their replies are typed frames rather than envelopes, and
a client may send a reply-marked frame that needs no handler at all.

RFC 0003 proposes a native adapter boundary for those protocols. Roadmap item
21.1.1 asks for the boundary, two runnable toy servers built on it, and the
proof that the settlement rules hold. This record fixes the shape of that
boundary and the ownership rules behind it.

## Decision drivers

- A native protocol must not require `Envelope`, `PacketParts`, a `Serializer`,
  bincode traits, a numeric route, or an `Option<u64>` correlation value.
- A framework-local operation ticket must never be a wire identifier.
- A peer's declared length alone must not authorize allocation.
- A reply context is consumed exactly once by completion or abandonment.
- Both the envelope path and the native path share one connection lifecycle:
  publication, setup with close and drain preemption, state lending, at-most-
  once teardown, and panic recovery.
- The server accepts any prepared application without carrying protocol type
  parameters into its accept loop, spawner or harness.
- The first native driver is interim and its limits are recorded rather than
  implied away.

## Options considered

### Option A: encode native protocols as envelopes

Map each native protocol frame into an `Envelope` with a synthetic route and
keep the transaction identifier in an application-level correlation field.

Rejected. The transaction identifier would become application state, the reply
would be rebuilt through the serializer, and the routing table would have to
pretend every protocol has numeric message types. It also forces bincode and
`Envelope` onto protocols whose specifications predate both.

### Option B: a separate native runtime alongside the envelope runtime

Give native protocols their own accept loop, connection task, setup hooks and
teardown path.

Rejected. It duplicates publication, setup preemption, state lending and
finalization, and it creates a second harness. Every lifecycle fix made after
the split would have to be made twice.

### Option C: a contract module and one shared lifecycle

Add `wireframe::adapter` for the framing, contract, action and settlement
vocabulary, parameterize the existing connection lifecycle over a driver, erase
the prepared application behind a sealed service trait, and keep every protocol
in an unpublished toys crate.

Adopted.

## Decision outcome

Option C is adopted. Implementation lands in roadmap item 21.1.1.

### The adapter contract

`NativeFraming` owns the per-connection `NativeDecoder` and `NativeEncoder` plus
`FrameLimits`. A decoder error is always malformed peer input; transport
errors arise only in the driver's own reads and writes. The driver owns the
read buffer and enforces both byte caps, so a declared length alone never
authorizes allocation.

`NativeAdapter` is a synchronous, bounded contract with three calls. `open`
creates per-connection state once setup has produced its value. `classify`
turns one complete frame into zero or more bounded `Action`s on an `ActionSink`
that issues a ticket when a dispatch is accepted and rejects any push after a
close. `complete` consumes one `Operation<ReplyContext>` and a handler
completion, writes outbound frames to an `OutboundSink`, and returns a
`Disposition`. `abandon` consumes an unsettled `Operation` and receives no
sink, so abandonment can never write output.

`NativeHandler` receives a request and a `NativeRequestContext` carrying the
connection view and the local operation ticket. All associated types are
`Send + 'static`; the adapter and handler are `Send + Sync`; adapter state is
`Send` only. The handler future is `Send`, so it can be stored and driven by
the server's task. This resolves RFC 0003's open question in favour of `Send`.

### Pending ownership and settlement

A non-cloneable `Pending { ticket, context }` is created when an action is
accepted, not when it is dispatched, and stored in a table owned by the
lifecycle shell outside the cancellable processing future. It is consumed by
exactly one of `complete` or `abandon`.

The ledger of outstanding tickets is a fixed-capacity slot array allocated once
per connection. Issuing adds an ordinal below `next_ordinal` to a free slot;
settling moves an outstanding ordinal out; closing refuses further issues
without preventing settlement. Tickets carry a generation so one connection's
table cannot settle another's ticket.

The driver marks the ledger before calling the adapter. A handler panic leaves
the in-flight operation in the pending table, so the shell abandons every
remaining context with `ProcessingPanicked`, finalizes teardown, and re-raises
the panic for the spawner to count once. A panic inside an adapter call is
detected by a guard that sets a torn flag on unwind: with the adapter state
torn, the shell makes no further adapter calls and drops the remaining contexts
with one `error!` event. That is an accepted gap, documented beside the
runtime's existing finalization gaps.

Kani proves the ledger invariants within a bounded capacity, a property test
checks the ledger against a set model over longer traces, and
`verus/native_settlement.rs` proves the unbounded trace theorem on an
independent model, with the abstraction relation and the Kani harnesses named
in the proof header.

### Hosting and the shared lifecycle

The protocol-neutral skeleton of `process_connection` moves to
`src/app/connection_lifecycle.rs`. It publishes the connection, runs setup with
close and drain preemption, arms the finalizer, runs a driver-supplied
processing future under `catch_unwind`, calls the driver's exit hook, finalizes
teardown at most once, and re-raises a recovered panic. The envelope path and
the native path are two `ConnectionDriver` implementations.

The server no longer carries the serializer, packet, codec and connection-state
type parameters. `WireframeServer<F, T = (), S = Unbound>` hosts any factory
whose application implements the sealed public `ServerApplication` trait, whose
`prepare` yields an `Arc<dyn ConnectionService>`. The accept loop, spawner and
harness hold the erased service and read an optional preamble before handing
the rewind stream over.

### Interim serial driver

The 21.1.1 native driver is serial: one operation is in flight per connection,
and reads do not progress while a handler runs. It races the whole loop,
including writes, against the connection's shutdown and drain signals. A
handler is cancelled by dropping its future; its context is then abandoned with
cause `Cancelled`. Roadmap item 21.2.2 replaces this driver.

The shipped serial driver deliberately lacks the envelope path's read timeout,
inactivity deadline, push queues, recovery hook, memory budgets, middleware,
fragmentation and message assembly, streaming responses, and concurrent
operations. It enforces per-frame action, pending-operation, and inbound and
outbound byte limits, flushes output before every handler await and before the
next read, and honours graceful and immediate close modes.

### Handler-visible fields

The native handler sees the connection view (connection identifier, peer
address, accepted preamble and lent setup value), the request's local operation
ticket, and the request the adapter chose to dispatch. Each toy exposes only
the fields its handler must interpret:

| Toy        | Visible to the handler              | Kept in the reply context                   |
| ---------- | ----------------------------------- | ------------------------------------------- |
| Modbus TCP | unit identifier, protocol data unit | transaction identifier, protocol identifier |
| Hotline    | transaction type, parameter payload | transaction identifier                      |

Table 1. Handler-visible fields and retained reply context for each toy.

Hotline's transaction type is visible because the handler distinguishes a login
(type 107) from an unsupported request; the transaction identifier is not,
because only the reply needs to copy it.

## Consequences

- Protocols outside the envelope shape can be served without weakening the
  envelope path, and every lifecycle guarantee applies to both.
- `WireframeServer` and `AppFactory` change shape in one breaking step; the
  crate is `0.4.0-alpha1` and no aliases are kept.
- The adapter trait is expected to change at 21.1.2 (recoverable decode),
  21.2.1 (byte charges) and 21.2.2 (unsolicited output and deadlines); enums
  that will grow are `#[non_exhaustive]`.
- The new public boundary has no serializer or envelope bound in any signature.

## Addendum 2026-12-24: decoder byte accounting, guarded abandonment and generation exhaustion

This addendum extends "Decision outcome" and the "Pending ownership and
settlement" subsection; it supersedes nothing in them.

- The inbound byte cap counts bytes a decoder consumes into its own state for
  the frame in progress, not only bytes left in the driver-owned buffer. A
  decoder that consumes chunks and returns `NeedMoreBytes` therefore cannot
  exceed the cap, and end of stream with consumed or buffered bytes is a
  malformed truncated frame. The `NativeDecoder` contract states this and
  requires bytes past a yielded frame to stay in the driver buffer.
- A panic while `NativeAdapter::abandon` is releasing a context is caught by
  the driver shell: the torn-state error event names the remaining context
  count, those contexts are dropped without further adapter calls, and the
  panic is re-raised so the shared lifecycle still finalizes teardown and
  propagates it. A processing panic remains the panic re-raised; the cleanup
  panic is re-raised only when processing did not panic.
- The process-wide generation counter reserves `0` and `u64::MAX` and fails
  closed at exhaustion with `NativeSessionError::ResourceExhausted` and
  `ResourceKind::SessionGenerations`, reported before the adapter's `open`. Two
  live ledgers therefore never share a generation.
- The Kani harnesses assert the exact `issue` and `settle` transitions and the
  returned ticket against the abstract model, with a symbolic runtime limit and
  a symbolic ledger generation, and require the same outcome and error class
  the model predicts for every success and failure; the close harness compares
  the state before and after `close`. The model-to-production step
  (`L-refines`) is therefore checked rather than only the invariants.

## References

- [RFC 0003: native message adapter boundary](../rfcs/rfc-0003-native-message-adapter-boundary.md)
- [ADR 004: pluggable protocol codecs](adr-0004-pluggable-protocol-codecs.md)
- [ADR 005: serializer abstraction beyond bincode](adr-0005-serializer-abstraction-beyond-bincode.md)
- [ADR 012: prepared application templates and connection-local runtimes](adr-0012-prepared-application-templates-and-connection-local-runtimes.md)
- [ADR 031: lend connection identity and state to handlers](adr-0031-lend-connection-identity-and-state-to-handlers.md)

## Addendum: 2026-12-28 — scope of the settlement guarantee

The exactly-once callback guarantee in “Pending ownership and settlement”
assumes the adapter itself does not panic. If an adapter call unwinds, the
driver drops remaining contexts without calling `complete` or `abandon` again.
A handler panic still allows the driver to abandon outstanding operations.
