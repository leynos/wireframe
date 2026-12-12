# Architectural decision record (ADR) 028: server-initiated connection close

## Status

Accepted on 2026-12-07, proposed on 2026-12-04. A server may close one
connection gracefully, with its accepted output flushed under a deadline, or
immediately, from a handler response, a push handle, a session registry entry,
or a server drain.

An application can close one server connection, gracefully or immediately, from
a handler, from another task, or through a server stop with a drain deadline.
The change is implemented by issue
[#1017](https://github.com/leynos/wireframe/issues/1017).

## Date

2026-12-04.

## Context and problem statement

An application had no public way to close a connection. A handler could not end
its own connection after its reply, another task could not disconnect a
connection it held a handle or an identifier for, and a server stop could not
promise that a final message had been written before the socket closed. The
only routes were indirect: a streamed reply that yielded a protocol error, or a
decoder failure on the next inbound frame. Both report an error, and neither
reaches a connection other than the handler's own.

Protocols need this routinely. Hotline closes the requester on a disallowed
operation and sends a notice before a kick; MQTT disconnects the previous
holder of a client identifier; SMTP sends `421` and closes; WebSocket sends a
close frame before the transport close; PostgreSQL terminates a backend and
reports `57P01` on shutdown. Any server that enforces an idle, flood, or abuse
policy needs the same tool.

[RFC 0003](../rfcs/rfc-0003-native-message-adapter-boundary.md) and
[RFC 0004](../rfcs/rfc-0004-duplex-session-driver.md) describe close for the
future adapter and session driver, and RFC 0004 leaves open how a graceful
close requested by any task reconciles with
[ADR 014](adr-0014-server-shutdown-ownership-and-terminal-observation.md),
whose shutdown contract permits queued pushes to be discarded. Neither gives
the shipped `route` and push API anything to act with. This ADR decides that
interim capability and answers the open question for it.

## Decision drivers

- Close must be requestable from outside the connection's own task, by a
  caller that holds only a `PushHandle` or a `ConnectionId`, and from an
  application handler.
- The transport has exactly one owner. A requester must not write to, or
  close, a socket that another task is driving.
- A graceful close must write output the connection had already accepted, and
  must still be bounded when a peer stops reading or a handler never returns.
- An immediate close must stop the connection's work and release its
  transport within a bound for the work the preemption loop drives. Protocol
  work that runs synchronously before that loop starts, such as
  `on_connection_setup` execution, is not covered by that bound. A teardown
  callback runs afterwards and is never cut short.
- A requested close is a normal completion, not an error, and connection
  teardown must still run exactly once.
- Which connection to close, what to send first, and why are application
  policy. Wireframe supplies the mechanism only.

## Options considered

### Option A: a close control shared through the push handle (chosen)

Each connection's push queues carry a small shared control. A requester records
intent in it and cancels a token; the connection task reads the intent at its
own safe points and performs the close. The control is reachable wherever the
handle is: directly, through the `SessionRegistry`, and inside the connection
actor that delivers a handler's response.

### Option B: expose the per-connection cancellation token

Hand applications the token the server already gives each connection. This is
the smallest change, but the token means "stop": it abandons pending writes and
discards queued pushes, so it can only ever be an immediate close, and it
reports nothing back to the caller.

### Option C: a `Close` frame on the push queue

Queue a sentinel behind the application's final frame, so ordering alone
expresses "write this, then close". The sentinel would share lane capacity and
rate limits with data, could be refused or delayed by a full lane, cannot
express an immediate close, and would change the public frame type of every
queue.

### Option D: wait for the RFC 0004 session driver

Deliver close only with the full-duplex driver. This leaves a shipped server
unable to disconnect a peer for an unknown period, and the motivating consumer
cannot adopt the push API it already uses.

| Topic                        | Option A | Option B | Option C | Option D |
| ---------------------------- | -------- | -------- | -------- | -------- |
| Close from another task      | Yes      | Yes      | Yes      | Later    |
| Graceful, flush-before-close | Yes      | No       | Yes      | Later    |
| Immediate, bounded           | Yes      | Yes      | No       | Later    |
| Outcome reported to caller   | Yes      | No       | No       | Later    |
| Single transport owner kept  | Yes      | Yes      | Yes      | Yes      |
| Public frame type unchanged  | Yes      | Yes      | No       | Yes      |

_Table 1: Trade-offs for server-initiated close on the shipped API._

## Decision outcome

Option A. The public surface is the `wireframe::close` module and four entry
points:

- `PushHandle::request_close` and `PushHandle::close`;
- `SessionRegistry::request_close` and `SessionRegistry::close`, by
  `ConnectionId`;
- `Response::close_after`, for a handler's own connection; and
- `ServerShutdown::stop_with_drain`, for every connection of a server.

### Two modes

`CloseMode::Graceful { deadline }` stops reading, lets the handler and reply
already in flight finish, seals the push lanes, writes the frames they already
hold, and closes. Requests not yet dispatched — a buffered frame, messages
parked behind a streaming body, and a body still arriving — are discarded,
because a connection that has stopped reading cannot complete them. The seal is
also the push-admission cutoff: a push offered while the close drains is still
eligible for admission, entering its lane unless a full-lane policy discards
it, and the close deadline may abandon a queued write before it is sent; one
offered after the seal is refused. "Stops reading" therefore scopes inbound
input, not output offered in the meantime. `CloseMode::Immediate` cancels the
connection's work and closes without writing anything further.

The graceful deadline bounds the connection's work, up to the release of its
transport. When it passes, the connection closes as if the request had been
immediate. A teardown callback runs after the transport is released and is not
bounded by the deadline. The drain itself carries no idle grace: the caller
asked for the close and stated how long it may take, so a slow but reading peer
keeps the whole deadline.

### The connection task performs the close

A request never touches the transport. It moves the control from `Open` to
`Draining` or `Aborting` and cancels a token. The connection task acts in two
places:

- The connection loop observes a graceful request at a step boundary, and in
  the race that waits for its next unit of work. It then runs the drain and
  ends the loop cleanly.
- The loop future as a whole is raced against preemption: an immediate
  request, or a graceful deadline that has passed. Preemption drops the loop
  future. The loop detaches no task
  ([ADR 018](adr-0018-streaming-request-body-dispatch.md)), so dropping it
  cancels a stalled handler and a blocked write alike. This is what bounds an
  immediate close without the loop having to observe it at every await.

Either way the processing future returns `Ok(())`, the transport is dropped,
and the connection runtime finalizes as it does for any other ending, so
teardown runs exactly once
([ADR 012](adr-0012-prepared-application-templates-and-connection-local-runtimes.md)).

### Outcome is local transport evidence

`close` resolves once the connection has stopped processing and released its
transport, without waiting for a teardown callback, and reports one of three
outcomes. `Flushed` means every accepted frame was handed to the transport;
`Abandoned` means the connection closed without that evidence; `AlreadyClosed`
means there was no live connection, and is a reported no-op, not an error. None
of them is a delivery receipt, which matches the evidence classes of RFC 0004.

A drop guard publishes the ending, so a clean return, an error, an unwinding
panic, and a dropped connection future all release a waiting caller.

Requests are idempotent: the first graceful deadline stands, and an immediate
request escalates a graceful close that is still draining. Queues built
directly with `PushQueues::builder` have no connection task, so a request
against them is refused with `CloseError::Unattached` instead of waiting for a
close that cannot happen.

### A handler closes its own connection through its response

`Response::CloseAfter { reply, mode }` wraps any other response. The server
delivers the reply exactly as it would unwrapped, and the connection actor
records a graceful close before the reply is delivered and an immediate close
once it has been written. It is reported as a normal completion: nothing is
logged at warning level or counted as an error. A graceful deadline runs from
the moment the handler returns its response and the route service publishes it,
so it bounds the reply, any middleware still running after the handler
returned, and the drain behind them: a streamed reply still being written when
the deadline passes is abandoned, and the connection closes immediately. The
publication instant precedes any post-handler middleware, so the loop can
enforce the deadline while that middleware is pending. The connection hands the
route a shared slot, and middleware that rebuilds the request must carry that
slot onto the rebuilt request with `ServiceRequest::carry_close_from`; without
it the handler's close cannot reach the connection, and the route service logs
the absence instead of substituting a hidden fallback. Forwarding the original
request keeps the slot it carries. A spawned task does not inherit any
connection state, so a request rebuilt in that child without the carried slot
cannot publish; such a reply still carries its own close, so forwarding it
preserves the close, but the deadline cannot bound middleware that waits
outside the connection's task. A public connection scope for middleware is
tracked by issue #1014. A middleware that calls the route more than once keeps
every response: each call publishes its own entry and the reply takes the entry
its own call published, so a second body or close cannot overwrite the first.
Middleware that replaces the response discards its body but does not cancel the
close: a graceful close keeps the handler's deadline and bounds the
replacement, and an immediate close is applied after the replacement is
written, though an earlier route call's graceful deadline still bounds that
delivery. A graceful close is recorded before the reply is delivered, so its
deadline bounds that delivery; an immediate handler close is applied after the
reply has been written, because an immediate close still delivers its reply in
full. A handler must not await `PushHandle::close` on its own connection: an
immediate request pre-empts the handler at once, and a graceful request
pre-empts it when the deadline passes, so the await never returns an outcome to
the handler and the connection closes without it.

Only routes registered with `route_response` or `route_fallible_response`, and
the application's fallback handler, return a `Response`. Giving every handler
and middleware a connection scope is the subject of issue
[#1014](https://github.com/leynos/wireframe/issues/1014); when it exists, it
can expose the same control.

### Server stop with a drain deadline

`ServerShutdown::stop_with_drain(deadline)` is a two-step stop. The supervisor
cancels a token that only the accept loops observe, so nothing new is accepted,
and every connection treats the server's drain signal as a graceful close
bounded by the same deadline. The worker token of ADR 014 is cancelled only
once that drain is over: every tracked task finished, the deadline passed, or
`stop()` was called meanwhile. This resolves the open question in RFC 0004 for
the shipped API without changing what `stop()` does; ADR 014 records the
amendment in a dated addendum.

### Consequences

- An application can implement kick, ban, idle-limit, and farewell policies,
  and a clean shutdown notice, on the shipped API.
- `Response` gains a variant, which is a compile-time break for exhaustive
  downstream matches. The migration guide records it.
- Every `PushHandle` carries a close control, including handles for queues no
  server connection drives. Those refuse the request explicitly.
- A graceful close discards input the connection had read but not dispatched.
  A protocol that must answer everything it has received should not close until
  it has done so.
- An immediate close, and an expired deadline, drop a running handler at an
  await point. A handler that must not be interrupted needs its own guard, as
  it already did for a dropped connection future.
- The drain deadline bounds connection work and a setup callback that has not
  finished, which is dropped without teardown because it produced no state. It
  does not bound a teardown callback: teardown must run exactly once and is
  never cut short, so `drained()` waits for a slow one.
- There is still no control over `SO_LINGER` or over whether the socket ends
  with FIN or a reset. A peer that has sent bytes the server never read may
  observe a reset in place of a clean end of stream.
- The RFC 0004 driver inherits these semantics as its starting point. It
  remains free to refine them, in particular for independent lanes and for
  per-operation settlement, which the shipped loop does not have.

## Addendum: 2026-12-07 — handlers and middleware have a connection scope

[ADR 030](adr-0030-lend-connection-identity-and-state-to-handlers.md) gives
route and streaming handlers, middleware, and connection setup a
`ConnectionView` naming the connection and lending its setup value. The
decision above stands; the statements below are superseded to the extent
described.

### Superseded: "A public connection scope for middleware is tracked by issue #1014"

That scope exists. Middleware reads the view from `ServiceRequest::connection`,
and a `from_fn` callback reads it from `Next::connection`. The close slot this
ADR introduces is separate, and a middleware that rebuilds a request must still
carry it.

### Superseded: "Giving every handler and middleware a connection scope is the subject of issue #1014"

Every dispatch surface now receives the view. It does not expose the close
control: that remains reachable through the connection's published
`PushHandle`, as this ADR specifies. A handler still must not await
`PushHandle::close` on its own connection.

## References

- [ADR 012: prepared application templates and connection-local runtimes](adr-0012-prepared-application-templates-and-connection-local-runtimes.md)
- [ADR 014: server shutdown ownership and terminal observation](adr-0014-server-shutdown-ownership-and-terminal-observation.md)
- [ADR 018: deliver streaming request bodies to route handlers](adr-0018-streaming-request-body-dispatch.md)
- [RFC 0003: native message adapter boundary](../rfcs/rfc-0003-native-message-adapter-boundary.md)
- [RFC 0004: duplex session driver](../rfcs/rfc-0004-duplex-session-driver.md)
- [Issue #1017](https://github.com/leynos/wireframe/issues/1017)
- [Issue #1014](https://github.com/leynos/wireframe/issues/1014)
