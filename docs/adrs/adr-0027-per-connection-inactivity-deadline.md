# Architectural decision record (ADR) 027: per-connection inactivity deadline

## Status

Accepted on 2026-12-04.

wireframe provides a first-class, connection-scoped inactivity deadline. The
application configures it with `WireframeApp::inactivity`, the application or
protocol decides what re-arms it, and the expiry is delivered on the
connection's own task to `WireframeProtocol::on_inactivity_expired`. The change
is implemented by issue
[#1021](https://github.com/leynos/wireframe/issues/1021).

## Date

2026-12-04.

## Context and problem statement

A protocol often has to act when a connection has done nothing useful for a
protocol-defined period. MQTT closes a connection after one and a half
keep-alive intervals, IEC 60870-5-104 sends a test frame when its `t3` timer
expires, IRC closes after a `PING` timeout, SMTP bounds each command, and the
Hotline server marks a session idle on one expiry and disconnects it on
another.[^1] In each case the protocol, not the transport, decides what counts
as activity, and expiry may send a frame, change state, or close.

wireframe had no way to express this. The per-connection read timer,
`read_timeout_ms`, only wakes the loop to purge expired partial messages; no
hook observed the wake-up, and the users' guide told applications to bound idle
time themselves. An application could not build the facility on the server API,
because a handler cannot identify its connection
([#1014](https://github.com/leynos/wireframe/issues/1014)) and nothing public
closes one ([#1017](https://github.com/leynos/wireframe/issues/1017)).

The decision is whether to document a recipe once those two issues land, or to
provide the deadline as a mechanism of its own.

## Decision drivers

- Activity is protocol-defined. Raw bytes, a complete physical frame, and a
  processed logical message are different events, and a peer must not be able
  to hold a connection open by trickling a message it never finishes.
- Expiry must be able to write a frame, change state, or close, and a closing
  frame must not race the close it announces.
- The connection must end as one normal completion, so teardown runs exactly
  once and no error is counted.
- The deadline must be testable with an injected clock.
- `read_timeout_ms` must keep its meaning, and wireframe must not generate
  keep-alive frames or adopt any protocol's timer values.

## Options considered

### Option A: a documented recipe on top of connection identity and close

Resolve [#1014](https://github.com/leynos/wireframe/issues/1014) and
[#1017](https://github.com/leynos/wireframe/issues/1017), then document how an
application runs its own timer task for each connection and closes on expiry.

This adds no mechanism, but it leaves every application to write the same
timer, its cancellation, and its teardown. The expiry would run on a different
task from the connection, so a closing frame and the close would be two
requests that the connection orders, and the application would have to reason
about a reply that is part-written when its timer fires. It also depends on two
issues that have not landed.

### Option B: a first-class deadline owned by the connection

Give each connection a deadline that wireframe times and cancels, that the
application or protocol arms and re-arms, and whose expiry the connection
delivers on its own task between steps of its loop.

This costs a new builder method, a protocol hook, and a small public module. It
needs neither open issue: the connection closes itself, and the hook already
receives the connection's context.

### Option C: change `read_timeout_ms` to close idle connections

Reinterpret the existing read timer as an idle timeout.

This would silently change shipped behaviour, would define activity as frame
arrival, and could not express an expiry that only sends a probe or changes
status.

## Decision outcome

Option B is adopted.

### Ownership

wireframe owns the clock, the timer, and cancellation. The deadline runs on
Tokio's clock, the one every other timer in the connection loop already uses,
so a test injects it by pausing the runtime; the `monotony` clock that measures
connection duration reads time but cannot wake a task. The deadline is one
value in a `tokio::sync::watch` channel: an `InactivityHandle` writes it from
any task, and the connection's timer reads it, so a re-arm wakes the connection
without a lock.

The application decides what counts as activity. `InactivityConfig` carries an
`ActivityRule` for automatic re-arming:

- `CompletedMessage`, the default, re-arms when an inbound frame completes a
  logical message and when the reply cycle for one ends. A fragment, a
  non-final frame of a multi-frame message, and a frame that fails to decode do
  not re-arm it.
- `InboundFrame` additionally re-arms on every frame the codec decodes.
- `Manual` re-arms on nothing.

Whatever the rule, `InactivityHandle::touch` re-arms the deadline and
`InactivityHandle::disarm` silences it. The handle is exposed through
`ConnectionContext::inactivity`, so a protocol can keep a clone beside the
connection's push handle. Bytes of a frame that has not finished arriving never
re-arm the deadline under any rule: the earliest event wireframe observes is a
decoded frame.

The reply cycle counts under the default rule so that a handler that outlasts
the period does not expire its connection the moment its reply is written. The
deadline still runs while the handler does; it is re-armed when the cycle ends.
A reply counts only as the end of a completed message's cycle. A streaming
handler may answer before its request body has finished arriving, and that
reply must not re-arm the deadline. The path that forwards a streaming
handler's reply therefore names what the reply answers, and the end of a reply
to an unfinished request is not offered to the deadline. The attribution is by
request, so such a reply cannot borrow the completion of another message.

### Delivery

The connection loop waits on the deadline beside its other work and also checks
it within every step, so a connection kept busy by pushes, or by frames that
never complete a message, still reaches the expiry. The check follows each
piece of awaited work in the step that could cross the deadline — failing a
stalled or expired body, and dispatching parked messages — and reads the clock
afresh each time, so a frame buffered after the deadline is never dispatched
ahead of the expiry. Writing a re-arming expiry's frames is awaited work too,
so the deadline is judged again after such a write. Delivery therefore happens
between steps, when no frame is part-written. The expiry is delayed while the
connection task is inside a step, such as running a handler; the event reports
the whole idle time.

`WireframeProtocol::on_inactivity_expired` receives an `InactivityExpiry`, on
which it may queue frames, and returns an `InactivityDecision`:

- `Close`, the default, writes the frames the push queues had already accepted,
  then the expiry's frames, and ends the connection as a normal completion.
  Each of those writes is bounded by the connection's idle grace, so a peer
  that has stopped reading cannot hold the close.
- `Rearm` writes the frames as a push batch and starts another period.
- `Disarm` writes the frames and leaves the deadline silent until activity arms
  it again.

A connection with no protocol installed closes on expiry. The decision is
applied to the deadline before any frame is written, so a slow write cannot
deliver the same expiry twice; a re-armed period therefore starts when the hook
returns. A frame the connection read while it was busy is judged by when it
arrived: one read before the deadline passed is dispatched before the deadline
is judged, so its activity is counted first, and one read afterwards cannot
rescue a deadline that had already passed.

### Consequences

- `CustomProtocolHooks` gains an `on_inactivity_expired` field. A literal that
  ends in `..CustomProtocolHooks::default()` is unaffected.
- `ConnectionContext` now owns a reference-counted handle, so two crate-private
  setters that replace a context are no longer `const`.
- A `ConnectionActor` driven directly has no inactivity deadline; the mechanism
  belongs to the prepared server connection, which owns the inbound read.
- An expiry is delivered only between steps of the connection loop, and a
  handler or a streamed reply occupies one step for as long as it runs. A reply
  stream that never ends therefore defers the expiry indefinitely. Letting
  deadlines progress while a handler, response stream, or writer is pending is
  the duplex session driver's work, roadmap item 21.2.2 under
  [RFC 0004](../rfcs/rfc-0004-duplex-session-driver.md), which names this
  deadline among its success criteria.
- A handler still cannot reach its connection's handle, which waits on
  [#1014](https://github.com/leynos/wireframe/issues/1014). Until then,
  application-defined activity is recorded from a protocol hook or from a task
  that kept the handle from `on_connection_setup`.
- A public close requested from outside the connection remains
  [#1017](https://github.com/leynos/wireframe/issues/1017). An inactivity close
  does not depend on it.
- Each expiry increments `wireframe_inactivity_expiries_total`, labelled with
  the decision, and logs one debug event.

## References

- [RFC 0007](../rfcs/rfc-0007-budgets-scheduling-and-assembly.md), which names
  the inactivity deadline class.
- [RFC 0004](../rfcs/rfc-0004-duplex-session-driver.md), whose acceptance
  criteria include an adapter-rearmed inactivity deadline.
- [Users' guide: closing idle connections](../users-guide.md#closing-idle-connections).

[^1]: [Hotline session and transport contracts](https://github.com/leynos/hotline-protocol-docs/blob/44ee0e56fce90a1f549c6a1e46e5b71fa1e52c7d/docs/protocol/session-transport-contracts.md#activity-clocks-and-incomplete-input).

## Addendum: server-initiated close precedence (2026-12-07)

Issue [#1017](https://github.com/leynos/wireframe/issues/1017) now provides a
public server-initiated close. This supersedes the "Consequences" entry that
said such a close remained outstanding.

The two mechanisms meet at the same boundary between units of work. A close
already requested when the connection reaches that boundary is carried out
first, and the due inactivity expiry is not delivered; a graceful close flushes
the output it had already accepted before the transport closes. A close
requested while a handler or a streamed reply is running waits for that work,
exactly as the expiry does. The composition is exercised on a real socket by
`tests/connection_lifecycle.rs`, the regression for issue
[#931](https://github.com/leynos/wireframe/issues/931).
