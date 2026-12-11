# Architectural decision record (ADR) 029: carry the decoded preamble into the connection context

## Status

Accepted on 2026-12-04. `WireframeServer` keeps the preamble it decoded once
the success callback accepts it, and moves it into the connection that follows.
Protocol hooks read it from `ConnectionContext::preamble::<P>()`. The change is
implemented by issue [#1015](https://github.com/leynos/wireframe/issues/1015)
and is an interim hand-off:
[RFC 0005](../rfcs/rfc-0005-negotiated-transport-entry-points.md) owns
negotiated setup and its session metadata.

## Date

2026-12-04.

## Context and problem statement

`WireframeServer` decoded a typed preamble, lent it to the success callback,
and then dropped it. `complete_handshake` returned only the bytes that followed
the preamble, and the callback returns `io::Result<()>`, so neither the decoded
value nor anything derived from it reached the connection.

A protocol whose opening exchange selects per-connection behaviour therefore
needed a side channel. mxd, a Hotline server, copies its handshake into a Tokio
task-local and mirrors it in a process-wide registry keyed by task identifier,
then takes the entry back out when the application is built. That registry
leaked entries for handshakes that were aborted
([mxd#324](https://github.com/leynos/mxd/issues/324)). Version 0.4.0 also
removes the consumer of that hand-off:
[ADR 012](adr-0012-prepared-application-templates-and-connection-local-runtimes.md)
makes the application factory run once per server rather than once per
connection, so the factory can no longer collect a per-connection value.

The need is general. PostgreSQL startup parameters, MySQL capability flags, the
AMQP protocol header, the PROXY protocol's source address, and SOCKS method
selection all arrive before framed traffic and shape the connection that
follows.

The peer address already made this journey. The accept loop resolves it, the
spawner forwards it through `PreparedApp::handle_connection_with_shutdown`, and
it surfaces as `ConnectionContext::peer_addr`. The preamble is produced at the
same point and has the same lifetime.

## Decision drivers

- The hand-off must not use global or task-local state: the value belongs to
  one connection and must be released with it.
- A handshake that fails to decode, is rejected by the success callback, or is
  abandoned by shutdown must leave nothing behind.
- The carried type is the consumer's own. Wireframe must not interpret it, and
  must not grow sub-protocol, version, or capability fields.
- `WireframeApp` and `PreparedApp` have four type parameters and are not
  generic over the preamble. The preamble type belongs to `WireframeServer`.
- The existing callback signatures should not change. Issue
  [#1023](https://github.com/leynos/wireframe/issues/1023) is reworking the
  failure path, and a second signature change would collide with it.
- The interim shape must not pre-empt RFC 0005, nor the handler-facing
  connection state that issue
  [#1014](https://github.com/leynos/wireframe/issues/1014) designs.

## Options considered

### Option A: own the decoded preamble in `ConnectionContext`, type-erased

Keep the decoded `T` after the success callback returns `Ok`, move it into the
connection beside the peer address, and store it in the `ConnectionContext`
that every protocol hook already receives. The context holds it as
`Arc<dyn Any + Send + Sync>` and exposes one typed accessor,
`preamble::<P>() -> Option<&P>`.

No callback signature or type parameter changes. A mismatched `P` is reported as
`None` rather than rejected at compile time.

### Option B: let the success callback return a typed value

Change `PreambleSuccessHandler<T>` to return `io::Result<V>` and carry `V`.
This lets a consumer carry a derived value instead of the whole preamble, but
it breaks every existing success callback, adds a type parameter to
`WireframeServer`, and still needs erasure or a new application type parameter
to reach the connection.

### Option C: add a preamble type parameter to the application

Make `WireframeApp<S, C, E, F>` and `PreparedApp` generic over a fifth
parameter and pass `&P` to setup. The access is checked at compile time, but
every signature that names the application changes, and an application could no
longer be prepared once and served both by a server with a preamble and by
`handle_connection_result` without one.

### Option D: document a task-local scope

Establish a task-local around connection processing and let consumers read it.
This standardizes the workaround instead of removing it: the value's lifetime
is tied to a task rather than to a connection, and nothing prevents a handler
that spawns work from losing it.

| Topic                               | Option A | Option B | Option C | Option D |
| ----------------------------------- | -------- | -------- | -------- | -------- |
| No global or task-local state       | Yes      | Yes      | Yes      | No       |
| Existing callbacks keep compiling   | Yes      | No       | Yes      | Yes      |
| Application type parameters         | Four     | Four     | Five     | Four     |
| Type mismatch found at compile time | No       | No       | Yes      | No       |
| Consumer may carry a derived value  | No       | Yes      | No       | Yes      |
| Reaches existing protocol hooks     | Yes      | Yes      | No       | Yes      |

_Table 1: Trade-offs between the considered options._

## Decision outcome

Option A is adopted.

### Ownership

`complete_handshake` returns the accepted preamble together with the leftover
bytes. `process_stream` wraps it in a crate-private `DecodedPreamble` and moves
it into the connection inside a crate-private `ConnectionOrigin`, which groups
the two accept-side facts a connection starts with: the peer address and the
preamble. The origin replaces the bare `peer_addr` parameter on
`handle_connection_with_shutdown` and on the processing contexts beneath it, and
`ConnectionContext::from_origin` consumes it when the connection's context is
built.

The decoded value is a local of `complete_handshake` on every other path. A
decode failure, a rejecting success callback, and a handshake abandoned by
shutdown each drop it before the function returns, so no connection, registry,
or task retains it. An accepted preamble is dropped with its connection, unless
a hook cloned the context and kept the clone: the preamble then lives until the
last clone is dropped.

### Access

`ConnectionContext::preamble::<P>()` returns `Some(&P)` when the connection was
accepted by a `WireframeServer` whose preamble type is `P`, and `None`
otherwise: for a different `P`, for a standalone `ConnectionActor`, and for a
stream passed directly to `PreparedApp::handle_connection_result`.

`WireframeProtocol::on_connection_setup` receives the context, so connection
setup sees the preamble for its own connection. Later hooks — `before_send`,
`on_command_end`, `handle_error`, `stream_end_frame`, and `on_eof` — see the
same value only if setup preserves the context: replacing it, for example with
`ConnectionContext::default()`, discards the preamble for every later hook on
that connection.

The value is shared by reference. `ConnectionContext` is `Clone`, so the
preamble sits behind an `Arc`; a consumer that needs to own a field copies it
out. The `Debug` output of the carrier names no contents, because a preamble
may hold credentials.

### Consequences

- A server left on the default `()` preamble carries a `()` value. It costs one
  small allocation per connection and reports nothing useful.
- `ConnectionContext` no longer has a trivial destructor, so the crate-private
  `set_context` helpers are no longer `const fn`.
- The preamble type must be `Send + Sync + 'static`, which the `Preamble`
  trait already requires.

## Goals and non-goals

- Goals:
  - Hand the accepted preamble to the connection that follows it without
    global or task-local state.
  - Retain nothing for a handshake that does not reach the application.
  - Leave every public callback signature unchanged.
- Non-goals:
  - Sub-protocol, version, or capability fields in Wireframe's preamble API.
  - Negotiated setup, phase transitions, or transport hand-off, which stay
    with RFC 0005.
  - Changing what route handlers, streaming handlers, and middleware receive.
    Issue #1014 owns that surface.

## Known risks and limitations

- **Route handlers do not receive the context yet.** `Handler`,
  `ResponseHandler`, `StreamingHandler`, and middleware are given the message
  only, as [ADR 017](adr-0017-remove-route-extractors-and-app-data.md) records.
  Until issue #1014 gives them a connection-scoped context, only protocol hooks
  can branch on the preamble. The value is stored on `ConnectionContext` so
  that exposing the context to handlers exposes the preamble with it.
- **`WireframeApp::on_connection_setup` takes no arguments**, so the
  lifecycle state `C` cannot be built from the preamble yet. That signature is
  also in the scope of issue #1014.
- **A wrong `P` is silent.** Asking for a type the server did not decode yields
  `None`, exactly as a connection with no preamble does. The server and the
  protocol name the type independently, so a consumer should treat `None` as a
  configuration error where a preamble is mandatory.
- **No public entry point supplies a preamble outside the server.** A consumer
  that owns its accept loop and calls `handle_connection_result` gets no value.
  RFC 0005's caller-supplied setup is the intended route for that case.

## Architectural rationale

The peer address and the preamble are both facts the accept side learns before
the application runs, and both have the connection's lifetime. Carrying them
together keeps one hand-off path instead of two, and placing the preamble on
`ConnectionContext` uses the type the developers' guide already designates as
the home for connection-local state. Type erasure is confined to one private
carrier with one typed accessor, which keeps the preamble type out of the
application graph that ADR 012 prepares once and shares across connections.

## Addendum: 2026-12-07 — handlers and setup read the preamble

[ADR 030](adr-0030-lend-connection-identity-and-state-to-handlers.md) gives
route handlers, streaming handlers, middleware, and connection setup a
`ConnectionView`, and that view exposes the accepted preamble through
`ConnectionView::preamble::<P>()`. The decision above stands; the statements
below are superseded to the extent described.

### Superseded: "Route handlers do not receive the context yet"

Handlers and middleware still do not receive `ConnectionContext`, which the
frame pipeline owns. They receive the view instead, built from the same
`ConnectionOrigin`, so `ConnectionView::preamble` and
`ConnectionContext::preamble` report the same value for one connection.

### Superseded: "`WireframeApp::on_connection_setup` takes no arguments"

The setup callback takes a `ConnectionView<'static>` that carries the preamble,
so the lifecycle state `C` can be built from it. The view shares the preamble
behind the reference count this ADR introduced, which is what lets a `'static`
view hold it.

### Superseded: the handler surface in _Goals and non-goals_

"Changing what route handlers, streaming handlers, and middleware receive" was
out of scope here and is delivered by ADR 030.

### Extended: the preamble's lifetime

A handler's view borrows for the handler call and cannot outlive it. The
`'static` view passed to setup can be cloned and kept, exactly as a hook can
keep a clone of its `ConnectionContext`: the preamble is dropped with the
connection, or with the last such clone if setup kept one beyond it.

## Addendum 2026-12-10: connections handed to a raw phase

This addendum extends "Decision outcome"; it supersedes nothing.
[ADR 0027](adr-0027-supplied-client-transports-and-post-preamble-handover.md)
added `on_preamble_decode_outcome`, whose `PreambleOutcome::Handover` gives the
accepted stream to a raw-phase runner instead of the application. Such a
connection never builds a `ConnectionContext`, so there is no origin to carry
the preamble. `complete_handshake` returns the preamble only in its framed
outcome and drops it on hand-over, before the raw phase runs. The outcome
callback borrows the preamble, so an application moves whatever its raw phase
needs into the hand-over closure.

## Addendum: 2026-12-11 — preamble accessors agree only while the context keeps it

The 2026-12-07 addendum states that `ConnectionView::preamble` and
`ConnectionContext::preamble` "report the same value for one connection". That
holds only while protocol setup preserves the preamble in `ConnectionContext`.
If protocol setup replaces the context, its accessor can report no preamble
while the connection view still retains the accepted one, because the view
holds its own share.
