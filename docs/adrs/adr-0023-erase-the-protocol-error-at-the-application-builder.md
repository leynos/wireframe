# Architectural decision record (ADR) 023: erase the protocol error at the application builder

## Status

Accepted on 2026-12-04.

`WireframeApp::with_protocol` accepts a protocol with any `ProtocolError` type,
`route_fallible_response` accepts a handler that raises a typed error, and the
application carries the error between them as an `ErasedProtocolError`. The
change is implemented by issue
[#1024](https://github.com/leynos/wireframe/issues/1024).

## Date

2026-12-04.

## Context and problem statement

`WireframeProtocol` declares an associated `ProtocolError` type, and
`handle_error` receives a value of that type. `WireframeApp::with_protocol`
nevertheless accepted only `ProtocolError = ()`, and a `route_response` handler
returned `Response<Envelope, ()>`. On a server connection the hook could
therefore only ever be told that some error had occurred. The associated type
was public and unusable on the server path, and the rustdoc promised that the
restriction "may be relaxed in a future release".

Protocols with typed in-stream errors need the value: a Kafka error code, a
PostgreSQL `ErrorResponse` during a result stream, a MySQL `ERR_Packet` in the
middle of a result set, or a gRPC-style status trailer all decide what the
protocol records or how it closes.

Two facts constrain the design. Routes and the protocol are registered by
independent builder calls in either order, so there is no single point at which
both types are known. And the protocol error would otherwise appear in every
type that carries a handler's response: `WireframeApp`, `PreparedApp`, the
server and its factory bounds, `HandlerService`, and `ServiceResponse`, which
is part of the public middleware interface.

## Decision drivers

- A typed error raised by a streamed reply must reach `handle_error` unchanged.
- Applications that use `ProtocolError = ()`, or no protocol at all, must keep
  compiling without edits to their route registrations.
- The middleware interface must not gain a type parameter for a value
  middleware never inspects.
- The public surface should not expose `dyn Any` or a boxed error directly.
- The prepared connection keeps one hook owner and one `ConnectionContext`.

## Options considered

### Option A: a protocol error type parameter on `WireframeApp`

Add a fifth type parameter, defaulting to `()`, to `WireframeApp` and to every
type that carries a response. A mismatch between a handler and the protocol
becomes a compile error. The parameter spreads to `PreparedApp`,
`WireframeServer` and its factory bounds, `HandlerService`, `ServiceResponse`,
and the `Service` and `Transform` middleware traits. `with_protocol` would have
to change the builder's type, which invalidates routes registered before it
unless every registration is re-typed.

### Option B: erase the error at the builder boundary

Keep `WireframeApp` as it is. Give the `ResponseHandler` alias a protocol error
parameter that defaults to `()`. A registration method that is generic over
that parameter converts the handler's error to an opaque `ErasedProtocolError`
when the route is registered, and `with_protocol` wraps the protocol in an
adapter that recovers the typed value before it calls `handle_error`. A
mismatch is detected at run time.

### Option C: record the restriction as permanent

Deprecate the associated type, document it as unusable on the server path, and
name the typed application and adapter failures of
[RFC 0003](../rfcs/rfc-0003-native-message-adapter-boundary.md) as its
replacement. The hook keeps receiving `()`.

| Topic                                | Option A  | Option B | Option C   |
| ------------------------------------ | --------- | -------- | ---------- |
| Typed error reaches `handle_error`   | Yes       | Yes      | No         |
| Existing `()` applications unchanged | Mostly    | Yes      | Yes        |
| Middleware interface unchanged       | No        | Yes      | Yes        |
| Type mismatch detected               | Compiling | Running  | Not at all |
| New type parameters on public types  | Six       | One      | None       |

_Table 1: Trade-offs between the considered options._

## Decision outcome

Option B is adopted.

### The erased error

`wireframe::hooks::ErasedProtocolError` owns a boxed value of any
`Debug + Send + Sync + 'static` type. It keeps the value's `Debug` output and
type name, so a log line still identifies the error, and offers `is`,
`downcast_ref`, and `downcast`; a failed `downcast` returns the value intact.
Erasing an already erased value returns it unchanged, so erasure is idempotent.
The `Sync` bound exists because a connection task holds shared references to
its response state across suspension points, and the task must stay `Send`.

### Registration

`ResponseHandler<E, PE = ()>` names the error a handler's stream may raise as
`WireframeError::Protocol`. `WireframeApp::route_fallible_response` is generic
over `PE` and stores the handler behind the erased type, so routes that raise
different error types share one route table. Stream items are converted lazily,
as the connection polls them.

`route_response` keeps its signature and fixes `PE` to `()`. Making it generic
instead would have broken existing callers: a handler written inline that never
mentions the error type leaves `PE` unconstrained, and a defaulted parameter on
a type alias does not guide inference at a generic call. The typed registration
is therefore a separate method, and `route_response` delegates to it.

`with_protocol` accepts `P: WireframeProtocol<Frame = F::Frame>` with
`P::ProtocolError: 'static`, and stores the protocol behind a crate-private
adapter whose `ProtocolError` is `ErasedProtocolError`. `protocol()` and
`protocol_hooks()` on `WireframeApp` and `PreparedApp` therefore name the
erased type in their return types.

### Dispatch

A prepared connection's actor owns no hooks, so it cannot run `handle_error`
itself. It keeps the error that failed its latest response, and the completion
sequence takes it and reports it through the frame pipeline, which owns the
connection's hooks and context. The adapter downcasts the value to the
protocol's `ProtocolError` and forwards it. The order of the completion
sequence is unchanged: error, no terminator, completion.

### A mismatched error type

A handler may raise a type the installed protocol does not declare. The value
cannot be passed to the protocol, so the adapter emits a `tracing` warning
carrying both type names and the connection identifier, and skips
`handle_error`. The warning omits the value itself, because its `Debug` output
may carry data that does not belong in a diagnostic. The rest of the sequence
is unaffected: the stream still ends without a terminator, `on_command_end`
still runs, and the connection still stops serving requests. That closing
behaviour predates this decision and belongs to the prepared server connection;
the
[streaming responses design](../multi-packet-and-streaming-responses-design.md)
describes how a directly driven actor differs.

Matching is on the value inside the erased error, not on the handler's declared
type. A protocol that declares `ErasedProtocolError` as its own `ProtocolError`
accepts every error: the adapter passes the erased value through untouched, and
the protocol downcasts it itself. Conversely, a handler whose error type is
`ErasedProtocolError` is matched on the value it wraps, because erasure is
idempotent.

Neither warning carries the error value. The connection actor's warning that a
protocol error ended a response names the connection, the peer, and the
correlation identifier, and the adapter's mismatch warning adds the two type
names. Before this decision the server path could carry only `()`, so the
actor's warning formatted the value harmlessly; with typed errors it would have
written arbitrary application data to the log.

### Consequences

- A protocol with a non-unit `ProtocolError` can be installed, and its
  `handle_error` hook receives the typed value a streamed reply raised.
- Existing applications compile unchanged where they register handlers and
  protocols. Code that names the return type of `protocol()` or
  `protocol_hooks()` must name `ErasedProtocolError` instead of `()`.
- A handler and protocol that disagree on the error type compile. The
  disagreement surfaces as a warning and a skipped hook, so it should be
  covered by a test that raises the error.
- `protocol()` returns the adapter, not the installed protocol object, so it
  cannot be downcast to the concrete protocol type.
- Each `route_response` call adds one boxed future per request for the erasing
  wrapper.
- `ConnectionActor` keeps one more optional field for the unreported error.
  An actor that owns hooks reports the error directly and never fills it.

## Known risks and limitations

- The adapter forwards each `WireframeProtocol` method by hand. A method added
  to the trait without a forwarding implementation would silently fall back to
  its default for every application. The end-to-end protocol hook tests in
  `tests/server_protocol_hooks.rs` run through the adapter, but they detect a
  missing forwarding implementation only for the hooks they exercise. Every
  hook added to the trait therefore needs its own test through the adapter in
  that suite.
- The run-time check cannot be promoted to a compile-time check without
  Option A's type parameter. Should a consumer need that guarantee, a typed
  registration layer can be added in front of the erased one without changing
  this decision.

## Architectural rationale

The protocol error crosses one boundary: from the handler that raises it to the
protocol that interprets it. Everything between them, including middleware, the
route table, the connection actor, and the frame pipeline, moves the value
without reading it. Erasing the type for that passage keeps the intermediate
interfaces stable while both ends stay typed, and confines the cost of
flexibility to a single downcast at the point of use.
