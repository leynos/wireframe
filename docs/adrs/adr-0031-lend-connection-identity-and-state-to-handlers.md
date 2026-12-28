# Architectural decision record (ADR) 031: lend connection identity and state to handlers

## Status

Accepted on 2026-12-04. Every route handler, streaming handler, and routed
middleware invocation receives a borrowed `ConnectionView` that names its
connection and lends the value `on_connection_setup` produced for it. Setup
receives the same view, carrying the connection's identity. Teardown still
receives the setup value by value, exactly once. The decision is implemented by
issue [#1014](https://github.com/leynos/wireframe/issues/1014).

This ADR amends
[ADR 012](adr-0012-prepared-application-templates-and-connection-local-runtimes.md)
and follows [ADR 017](adr-0017-remove-route-extractors-and-app-data.md); each
records the superseded text in a dated addendum.

## Date

2026-12-04.

## Context and problem statement

[ADR 012](adr-0012-prepared-application-templates-and-connection-local-runtimes.md)
made the application factory a startup factory: it runs once, and every
connection shares one `PreparedApp`. Version 0.3.0 ran the factory for each
connection, so a closure captured in the factory was per-connection state by
accident. Consumers relied on that. The mxd Hotline server builds a login
session, the negotiated handshake options, the peer address, and an outbound
connection identifier inside its factory and moves them into its middleware.

Version 0.4.0 left no supported replacement. The setup hook produced a value
that only teardown received, the hook itself was told nothing about the
connection it was setting up, and
[ADR 017](adr-0017-remove-route-extractors-and-app-data.md) removed the
extractor layer that had been the nominal route to connection information. A
handler could not learn its `ConnectionId`, its peer address, or any value
created for its connection.

The need is general. Any protocol with an authenticated or negotiated session
keeps state that an earlier message on the same connection set: PostgreSQL and
MySQL session parameters, the SMTP and IMAP command state machines, IRC
registration, MQTT client identifiers, Redis `AUTH` and `SELECT`, and Kafka's
negotiated API versions.

The question is how the runtime gives handler code access to connection
identity and to an application-owned, per-connection value, without
reintroducing a per-connection factory and without weakening the exactly-once
teardown contract.

## Decision drivers

- Teardown must still receive the setup value by value, exactly once, with no
  path on which a handler outlives it.
- Wireframe must own lifetime and lending only. The carried value is an opaque
  application type; the library has no notion of session, login, or privilege.
- The four dispatch surfaces — `route`, `route_response`, `streaming_route`, and
  `wrap` — must see the same connection, by the same means.
- The dependency must be explicit in a handler's signature, so a handler can be
  unit-tested by passing a value, not by establishing ambient state.
- `PreparedApp` stays shared and immutable, and `WireframeApp` keeps its four
  type parameters.
- No connection-scoped `Arc<Mutex<_>>` is introduced by the library.

## Options considered

### Option A: lend a borrowed view as an explicit argument (chosen)

Pass a view, `ConnectionView<'conn>`, to every handler and store it in
`ServiceRequest` for middleware. The view holds the connection identifier, the
peer address, and a type-erased shared borrow of the setup value, recovered with
`state::<T>()`. The runtime keeps owning the value and lends `&C` only while
the processing future is alive.

The borrow checker enforces the teardown contract: no handler future can hold
the state once processing has been dropped, so the finalizer is the value's
only owner when it hands the value to teardown. The cost is a signature change
on every handler alias, a lifetime parameter on `ServiceRequest`, and a `Sync`
bound on the setup value.

### Option B: an owned, reference-counted handle

Give handlers a `'static`, cloneable handle. This needs no lifetime on
`ServiceRequest` and lets a spawned task keep the handle. A clone that escapes
into a task outlives the connection, so teardown can no longer be given the
value by value: the runtime would need `Arc::try_unwrap` with a failure path,
or a lock-guarded slot that teardown empties and stragglers find vacant. Either
way the exactly-once contract becomes a run-time property, access costs a lock
or a reference count, and state cannot be borrowed across an `await`.

### Option C: a task-local scope around handler execution

Establish a task-local before polling a handler and expose an accessor. No
signature changes. The dependency becomes ambient: a handler's requirements are
invisible in its type, a unit test must construct the scope, and the value is
silently absent in any task the handler spawns. A task-local can also only store
`'static` data, so it inherits every cost of Option B.

### Option D: type the handlers by the state type

Make the aliases `Handler<E, C>` so the state arrives as `&C` with no downcast.
`on_connection_setup` changes `C` after routes may already be registered, so
routes would have to be registered after setup or re-typed, and `C` would
spread into `HandlerService`, `Middleware`, `Transform`, and `ServiceRequest`.
The downcast this avoids is a single type-identifier comparison.

### Option E: add parallel registration methods

Keep `route`, `route_response`, and `streaming_route` unchanged and add a
context-taking variant of each. Existing code keeps compiling, but the public
surface doubles, and the plain methods keep the gap this ADR closes.

| Property                                 | A: borrowed view | B: owned handle | C: task-local | D: typed by `C` | E: parallel methods |
| ---------------------------------------- | ---------------- | --------------- | ------------- | --------------- | ------------------- |
| Teardown by value, enforced statically   | Yes              | No              | No            | Yes             | Yes                 |
| Explicit in the handler signature        | Yes              | Yes             | No            | Yes             | Partly              |
| State borrowable across an `await`       | Yes              | No              | No            | Yes             | Yes                 |
| Existing handler code compiles unchanged | No               | No              | Yes           | No              | Yes                 |
| Keeps four type parameters               | Yes              | Yes             | Yes           | No              | Yes                 |
| One registration API per route kind      | Yes              | Yes             | Yes           | Yes             | No                  |

_Table 1: Options for lending connection identity and state._

## Decision outcome

Option A is adopted.

### The view

`wireframe::app::ConnectionView<'conn>` is a cheaply cloned value with four
accessors:

- `connection_id()` returns the `ConnectionId` under which the connection's
  push handle is published in the `SessionRegistry`;
- `peer_addr()` returns the accepted socket's peer address, when one exists;
- `preamble::<P>()` returns the preamble the server accepted for the
  connection, as
  [ADR 029](adr-0029-carry-the-decoded-preamble-into-the-connection-context.md)
  carries it; and
- `state::<T>()` returns `Option<&'conn T>`, borrowing the setup value.

The preamble and the state are held differently, because setup needs one and
cannot have the other. The state is borrowed for `'conn`, which is what lets
teardown take it by value. The preamble is immutable and shared behind the
reference count ADR 029 already gave it, so the `'static` view passed to setup
can carry it and setup can build its value from the opening exchange. The view
is therefore `Clone` and not `Copy`: cloning copies the identity and the
borrow, and shares the preamble. Borrowing the preamble instead would have kept
the view `Copy`, but a setup callback's future could then not use its view
after the first `await`.

`state` returns `None` when no setup callback is registered, when the value is
not a `T`, and during setup itself. The borrow is shared. Several handler
futures can be live on one connection — a streaming handler and the requests
parked behind it — so the library cannot lend `&mut C`. An application that
mutates its state gives it interior mutability, and one that needs part of the
state in a spawned task stores an `Arc` inside the value and clones it out.
Both choices stay with the application.

`ConnectionView::detached()` and the `with_connection_id`, `with_peer_addr`,
`with_preamble`, and `with_state` builders are public, so a handler or
middleware can be unit-tested without a connection.

The view is a new type and not the existing `hooks::ConnectionContext`. That
context is owned by the frame pipeline and lent mutably to `before_send` while
a handler future is still live, so it cannot also be lent to the handler.

### Handler and middleware signatures

- `Handler<E>` and `ResponseHandler<E>` take `(&E, ConnectionView<'_>)`.
- `StreamingHandler` takes
  `(RequestParts, RequestBodyStream, ConnectionView<'_>)`.
- `ServiceRequest` gains a lifetime and a `connection()` accessor, so routed
  middleware reads the view from the request it is already given. The `Service`
  trait keeps one request argument.
- `Next` gains `with_connection` and `connection`, which is how a `from_fn`
  callback reaches the view.

Each alias ties the returned future's lifetime to its arguments, so a handler
may hold the view, and the state it lends, across an `await`. `Handler<E>`
previously required a `'static` future; a `'static` future still satisfies the
new bound.

### Setup observes identity

`on_connection_setup` takes a callback of `Fn(ConnectionView<'static>) -> Fut`.
The view carries the identifier, the peer address, and the accepted preamble,
and lends no state.

To make that possible the connection is published before setup runs: the
runtime builds the push queues and claims the identifier, then awaits setup.
Setup can therefore look up its own push handle through `SessionRegistry::get`.
Frames queued during setup are delivered once the actor starts, as they already
were for the protocol-level setup hook.

The setup value must be `Send + Sync + 'static`. The `Sync` bound is stated
only on `on_connection_setup`: the registration captures a function that erases
`&C` to `&(dyn Any + Send + Sync)`, so no other `C` bound in the crate changes.

### Lending and teardown

`ConnectionRuntime::run` borrows the armed value from the finalizer, passes the
borrow into the processing future, and calls `finalize` only after that future
has been dropped. No reference count or lock is involved, and the processing
future cannot be made to outlive the borrow.

A handler panic is still recovered and finalized. Because handlers now observe
`C`, a handler that panics part-way through an update can leave the value
logically inconsistent, and teardown receives it in that condition. The
recovery point remains memory-safe, because `C` is only ever shared. An
application whose teardown depends on an invariant protects it with a poisoning
lock or re-validates it.

## Goals and non-goals

- Goals:
  - Give every dispatch surface the connection's identifier, peer address, and
    setup value.
  - Let setup build its value from the connection's identity.
  - Preserve exactly-once, by-value teardown.
- Non-goals:
  - Any notion of session, login, privilege, or presence in Wireframe.
  - A return to a per-connection application factory.
  - Restoring the extractor API that ADR 017 removed. A typed-handler layer
    still needs its own ADR once the RFC 0003 boundary settles.
  - Lending the state to `WireframeProtocol` hooks. They keep
    `hooks::ConnectionContext`, which carries the same identifier and peer
    address.

## Migration plan

1. Add a second parameter to every `route` and `route_response` handler and a
   third to every `streaming_route` handler. A handler that ignores the
   connection names it `_`.
2. Write `ServiceRequest<'_>` wherever a `Service` implementation or
   middleware function names the request type.
3. Add a parameter to every `on_connection_setup` callback, and make the value
   it returns `Sync`.
4. Move per-connection state out of factory closures into the setup value, and
   read it with `connection.state::<T>()`.

The [v0.4.0 migration guide](../v0-4-0-migration-guide.md) carries a tested
example of each step.

## Known risks and limitations

- Every handler signature changes. The change is mechanical, and the compiler
  reports each site.
- `state::<T>()` is checked at run time. Naming the wrong type yields `None`,
  not a compile error.
- A push-queue template that cannot be built now fails the connection before
  setup runs, so setup and teardown are both skipped. Previously setup had
  already run and teardown followed.
- A `middleware::from_fn` callback names one future type for every call, so
  that future cannot borrow a request whose lifetime varies. The adapter
  therefore hands the callback a request detached from its connection, and the
  continuation carries the view: `Next::connection` reads it, and `Next::call`
  re-attaches it to the forwarded request. A callback whose future owns its
  request keeps compiling. Routed middleware is written as a `Transform` and
  reads the view from the request directly.
- Setup can now reach its own push handle before anything drains the
  connection's queues, so an awaited push on a full queue could wait for a
  drain that was itself waiting on setup. The queues are therefore held while
  setup runs: an awaited push that finds a lane full returns
  `PushError::QueueFull` at once, and the refused frame is not queued. A push
  within capacity is accepted and delivered once the connection starts. The
  hold is released when the connection begins draining, after which a full lane
  is ordinary back-pressure. Draining during setup was rejected, because it
  would need framing state that
  [ADR 012](adr-0012-prepared-application-templates-and-connection-local-runtimes.md)
  deliberately builds after setup; so was a deadline on setup, which would
  bound the wait without telling the caller why its push failed. Issue
  [#1071](https://github.com/leynos/wireframe/issues/1071) records the contract.
- A connection is addressable while its setup runs, so it can be asked to
  close then. The wait on setup observes the connection's close control as well
  as the server drain: an immediate close, or a graceful close whose deadline
  passes, drops the setup future and ends the connection without teardown,
  because setup produced no value.
- The view travels on the request. Middleware that forwards a request it
  built with `ServiceRequest::new` forwards a detached view, and the handler
  behind it reads no state. Such middleware edits the request in place or
  copies the view with `with_connection`.
- The compatibility entry points on an unprepared `WireframeApp` follow the
  same contract, because they share the connection path.

## Verification

- `tests/connection_view.rs` drives two concurrent connections through
  `WireframeServer` and asserts that one handler observes different state,
  identifiers, and peer addresses on each, across `route`, `route_response`,
  `streaming_route`, and `wrap`, and that teardown receives each value once.
- `tests/connection_view/setup_push.rs` fills a single-slot queue from a setup
  callback, pushes once more, and asserts the refusal, the delivery of the
  accepted frame, one teardown, and a released registry entry.
- `tests/connection_view/setup_close.rs` requests an immediate close while a
  setup callback is pending and asserts the connection ends, its registry entry
  is released, and teardown does not run.
- `tests/preamble/view.rs` drives two concurrent connections that sent
  different preambles through `WireframeServer`, and asserts each reads its own
  in connection setup and in a route handler.
- `tests/middleware_connection.rs` covers the `from_fn` contract: a callback
  future that owns its request, the view read from `Next`, and the view
  restored on the forwarded request.
- Unit tests in `src/app/connection_view_tests.rs` and
  `src/app/connection_runtime` cover the view's accessors, publication before
  setup, and teardown after a handler panic.
- The behavioural suite carries `tests/features/connection_state.feature`,
  which drives the same server through two scenarios.

## References

- [Issue #1014](https://github.com/leynos/wireframe/issues/1014)
- [ADR 012: prepared application templates and connection-local runtimes](adr-0012-prepared-application-templates-and-connection-local-runtimes.md)
- [ADR 017: remove the unwired route extractors and application data API](adr-0017-remove-route-extractors-and-app-data.md)
- [RFC 0003: native message adapter boundary](../rfcs/rfc-0003-native-message-adapter-boundary.md)
- [v0.4.0 migration guide](../v0-4-0-migration-guide.md)

## Addendum: 2026-12-11 — a forwarding `from_fn` adapter

The "Known risks and limitations" item beginning "A `middleware::from_fn`
callback names one future type for every call" is superseded in part.

`from_fn` keeps that contract: its callback's future cannot borrow the
continuation, so it cannot await `Next::call`, and the request it receives
stays detached. A callback that forwards uses the new
`middleware::from_fn_boxed` adapter. Its callback returns
`BoxedMiddlewareFuture<'a, E>`, a boxed `Future + Send` bounded by the
continuation's lifetime, so the future may borrow `Next` across the await. The
cost is one box per request. The request remains detached, and `Next::call`
still re-attaches the view to the forwarded request.

The "Verification" entry for `tests/middleware_connection.rs` is extended: the
suite now transforms a forwarding `from_fn_boxed` callback and dispatches a
request through it, where it previously only constructed `from_fn` values and
never exercised their bounds.

## Addendum: 2026-12-11 — teardown is not unconditional cleanup

The Status section says teardown "still receives the setup value by value,
exactly once". That remains the contract for a connection the runtime finishes,
but it is not an unconditional guarantee: if the connection future is aborted
after setup completes, the runtime cannot await teardown. Applications must not
rely on teardown as their only cleanup; the developers' guide records the
exception.

## Addendum: 2026-12-14 — `try_push` shares the setup refusal

The setup-hold paragraph under "Known risks and limitations" says the hold
makes an _awaited_ push on a full lane return `PushError::QueueFull` at once,
and that a non-blocking `try_push` keeps its own contract during setup. The
second half is superseded: it let `try_push` with `DropIfFull` or
`WarnAndDropIfFull` report `Ok(())` after dropping or dead-lettering a frame
that no drain would ever relieve, so a caller could not tell a queued frame
from a discarded one.

A full lane now reports `PushError::QueueFull` under every policy while the
hold is set, and the frame is neither queued nor dead-lettered. After setup has
returned, the drop policies keep their usual meaning. This closes the
acceptance gap issue [#1071](https://github.com/leynos/wireframe/issues/1071)
recorded.

## Addendum: 2026-12-24 — native adapters and issue #1014

Issue #1014 is partly resolved for the native path. `NativeRequestContext`
carries the same borrowed `ConnectionView` as the envelope path, so a native
handler sees the connection identifier, peer address, accepted preamble and
lent setup value, and the setup value still passes to teardown at most once.

The native request fields a handler sees are chosen by the adapter for its
protocol rather than by the framework. ADR 034 records the shipped table:
Modbus exposes the unit identifier and protocol data unit while keeping the
transaction and protocol identifiers in the reply context; Hotline exposes the
transaction type and parameter payload while keeping the transaction identifier
in the reply context. A protocol that needs another header field in the handler
returns it inside its own request type. The allowed field set for envelope
handlers remains open under issue #1014.

## Addendum: 2026-12-28 — processing borrow in the shared lifecycle

Under [ADR 034](adr-0034-native-protocol-adapter-boundary.md), the borrow
formerly held by `ConnectionRuntime::run` now spans the processing future in
`run_connection_lifecycle` in `src/app/connection_lifecycle.rs`. The finalizer
retains ownership of the setup value. The driver receives the lent state in
`ProcessInput`, and the borrow ends before teardown takes the value.
