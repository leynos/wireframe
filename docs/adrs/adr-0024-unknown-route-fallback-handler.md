# Architectural decision record (ADR) 024: answer unknown routes with a fallback handler

## Status

Accepted.

`WireframeApp::fallback` registers an optional response handler that answers a
buffered message whose identifier has no registered route. The handler receives
the original identifier, correlation identifier, and payload, and may return any
`Response` variant. Implemented for issue
[#1016](https://github.com/leynos/wireframe/issues/1016).

## Date

2026-12-04.

## Context and problem statement

A frame with no matching route is logged and dropped, and the connection
continues. The application gets no hook, so it cannot answer an unknown
operation with a protocol-level error, and a conforming peer waits for a reply
that never comes. A consumer can only avoid this by registering a handler for
every identifier it might receive, or by making its codec rewrite unknown
identifiers to one reserved route.

Several protocols require an explicit answer to an unknown operation: Modbus
(exception code 01, illegal function), Redis (`-ERR unknown command`), IRC (421
`ERR_UNKNOWNCOMMAND`), MySQL (`ER_UNKNOWN_COM_ERROR`), 9P (`Rerror`), and the
memcached binary protocol (status `0x0081`). Hotline answers an unknown request
after login with status 1 and the text `Unknown transaction type!`; its type
field is 16 bits wide, so one handler per identifier is not practical.

The motivating consumer, mxd, works around both gaps. Its codec maps every
unrecognized type to route 0 before Wireframe sees it, which couples framing to
the route table. It also registers one empty handler per route whose reply is
overwritten by middleware. The second half of that workaround is no longer
needed: a handler registered with `route_response` returns the reply itself,
which may be one frame, several, a stream, or nothing. A consumer still cannot
adopt `route_response` for session-dependent replies until
[#1014](https://github.com/leynos/wireframe/issues/1014) gives handlers and
middleware access to connection identity and state.

[RFC 0003](../rfcs/rfc-0003-native-message-adapter-boundary.md) covers the end
state for native adapters ("Route selection is an adapter result, not an
implicit numeric cast", "Successful no-reply is not an error"). It does not
address the shipped `route` table, and no roadmap task names a fallback.

## Decision drivers

- An application must be able to answer an unmatched identifier without
  enumerating the identifier space.
- The original identity must survive: the handler needs the incoming
  identifier and correlation identifier to build a protocol reply.
- Nothing may change for applications that do not register a fallback.
- Wireframe must not invent a protocol error. What to answer, and whether to
  answer at all, belongs to the application.
- The mechanism must fit the existing prepared-route ownership model rather
  than add a second dispatch path.

## Options considered

### Option A: an optional fallback handler on the builder

`WireframeApp::fallback(handler)` stores one response handler for the whole
application. Dispatch consults it only after a buffered route misses, builds a
service for the incoming identifier, and forwards the handler's `Response`
through the existing reply machinery.

### Option B: a reserved fallback identifier

Reserve one route identifier (for example route 0) for unmatched messages and
require the application to register `route_response` on it.

Rejected. It gives an identifier reserved meaning, collides with application
protocols that use that identifier, and still forces a codec rewrite when the
incoming identifier must be preserved. The issue's non-goals rule it out
explicitly.

### Option C: run `wrap` middleware for the fallback

Wrap the fallback in the prepared middleware chain like a registered route.

Rejected. `ServiceRequest` carries only the correlation identifier and payload;
it has no message identifier. A prepared fallback service would therefore
rebuild the request envelope with an identifier it does not know.
`HandlerService::from_owned_route` pins an identifier at construction, so a
fallback service must be built per dispatch. Middleware may also replace the
request or reuse the service, so the identifier cannot be recovered further
down the chain. Running the middleware fold per dispatch would additionally
change how often `Transform::transform` runs: once per application today, once
per unknown message for the fallback. Middleware implementations legitimately
count, cache, or authenticate during `transform`, and that timing change would
silently alter them.

### Option D: also offer a streaming fallback

Accept a `StreamingHandler` for unmatched streaming request bodies.

Excluded. It extends the body lifecycle and the single dispatch slot to a
second consumer for no demonstrated need. An unmatched identifier is already
classified as buffered, so the buffered fallback covers it; a streaming
fallback would need new classification rules for identifiers that are not
streaming routes. It can be added later as an additive change if a consumer
asks for it.

### Option E: a built-in error reply

Have Wireframe answer an unknown identifier with a fixed error frame.

Rejected. The correct answer is protocol-specific, and sometimes the correct
answer is silence. Hotline, for example, must not answer an unmatched
reply-class frame. A built-in reply would be wrong for that case and could not
be overridden cleanly.

| Topic                       | Option A | Option B | Option C | Option D | Option E |
| --------------------------- | -------- | -------- | -------- | -------- | -------- |
| Preserves original identity | Yes      | No       | Yes      | Yes      | No       |
| No reserved identifier      | Yes      | No       | Yes      | Yes      | Yes      |
| Leaves middleware timing    | Yes      | Yes      | No       | Yes      | Yes      |
| Covers streaming bodies     | No       | No       | No       | Yes      | No       |
| Application chooses reply   | Yes      | Yes      | Yes      | Yes      | No       |

_Table 1: Trade-offs between the considered options._

## Decision outcome

Option A is adopted.

### Registration and replacement

`WireframeApp::fallback(handler)` stores one `ResponseHandler<E>` for the
application. Registering another fallback replaces the earlier one. The
fallback is not keyed by an identifier, so it neither occupies nor reserves one
and cannot collide with a registered route. It is carried unchanged through
`with_codec`, `serializer`, and `on_connection_setup`, and `PreparedApp` holds
it alongside the prepared route services.

### Precedence and identity

Dispatch looks up the registered route first. Only a miss consults the
fallback. The handler receives the original envelope, including the incoming
identifier and correlation identifier, and its reply travels the same
serialization, fragmentation, codec, and `before_send` path as any buffered
route's response. The handler chooses the reply frames' identifiers; the reply
inherits the request's correlation identifier where the reply path already does
that for registered routes.

The fallback runs after buffered assembly completes, so an assembled message
presents the identifier and correlation identifier recorded from its first
frame, and the fully assembled payload.

### Buffered-only scope

The fallback answers buffered messages only. The live and parked buffered
dispatch sites both select it, so a buffered message that waited behind a live
streaming body is answered in order like any other parked message.

Only an identifier registered with `streaming_route` opens a streaming request
body. An unregistered identifier is classified as buffered, assembled when an
assembler is installed, and can then reach the fallback; the fallback therefore
never receives a streaming body. The defensive branch that refuses a streaming
message finding no streaming handler is unchanged, and the internal
`StreamFallback` assembly outcome still delivers a completed message to an
existing streaming route.

### No reserved identifier and no built-in reply

No identifier has reserved meaning. Wireframe never synthesizes a reply for an
unmatched identifier. `Response::Empty` writes nothing and the connection
continues, which lets a protocol choose silence for some unmatched frames and
an error for others.

### Middleware exclusion and its consequence

`wrap` middleware does not run for the fallback. Consequently, middleware that
authenticates or authorizes a request does not protect the fallback. An
application that relies on `wrap` for authentication must either re-check
authorization inside its fallback handler or leave the fallback unregistered.
This is recorded in the users' guide's middleware section as well.

### Unchanged behaviour without a fallback

With no fallback registered, an unmatched identifier keeps the existing
behaviour: one warning naming `message_id` and `correlation_id`, the message is
dropped, and the connection continues.

### Diagnostics

Each fallback dispatch emits one `debug` event naming `message_id` and
`correlation_id` at both buffered dispatch sites. The no-fallback warning is
unchanged. No new metric is introduced: identifiers are unbounded, and the
existing handler and response metrics already observe the reply.

## Consequences

- The public API gains one builder method and one prepared field. The change is
  additive.
- A fallback is application-wide. Per-route or per-protocol fallbacks are not
  offered; an application that needs different answers must branch inside the
  handler on the identifier.
- The fallback cannot see the connection's identity or state directly. That
  limitation is the same one
  [#1014](https://github.com/leynos/wireframe/issues/1014) records for handlers
  and middleware, and resolving it should make the fallback a natural
  beneficiary.
- Because `wrap` authentication does not apply, the fallback is a deliberate
  hole in a middleware-based security boundary. Applications that authenticate
  in middleware must not rely on the fallback being protected.
- The feature answers the shipped `route` table. The native-adapter end state
  in [RFC 0003](../rfcs/rfc-0003-native-message-adapter-boundary.md) remains
  the long-term direction, and an adapter that produces a route selection can
  already represent an unknown result without this hook.
- Coverage: unit tests for storage, replacement, coexistence, and preservation
  across rebuilds; real-connection tests for identity, multi-frame and empty
  replies, precedence, middleware exclusion, the fallback-dispatch diagnostic,
  and the unchanged warning; both prepared and deprecated connection paths; a
  BDD feature for the reply, silence, and no-fallback scenarios; and
  compile-time fixtures pinning the borrow contract and the `PreparedApp`
  boundary.
- The parked-path name `StreamFallback` predates this decision and describes an
  assembler outcome, not an unknown-route handler. No identifier or name
  changes are made to it.

## References

- [#1016](https://github.com/leynos/wireframe/issues/1016): this change.
- [#1014](https://github.com/leynos/wireframe/issues/1014): connection identity
  and state for handlers and middleware.
- [#1018](https://github.com/leynos/wireframe/issues/1018): consumer acceptance
  criteria for RFCs 0003–0005.
- [RFC 0003](../rfcs/rfc-0003-native-message-adapter-boundary.md): the native
  message-adapter boundary and route selection as an adapter result.
- [ADR 018](adr-0018-streaming-request-body-dispatch.md): streaming request
  body dispatch, whose routes stay outside the fallback.
- [Users' guide: routes and envelopes](../users-guide.md#routes-and-envelopes):
  the documented behaviour of the fallback.
