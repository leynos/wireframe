# Architectural decision record (ADR) 0027: supplied client transports and post-preamble stream hand-over

## Status

Accepted on 2026-12-07.

`WireframeClientBuilder::for_stream` selects a caller-supplied
`AsyncRead + AsyncWrite + Unpin` stream, `connect_with` runs the client over
it, and `WireframeClient::into_transport` returns that stream with the bytes
the framing layer has buffered. On the server,
`WireframeServer::on_preamble_decode_outcome` accepts a `PreambleOutcome` that
can hand the owned `TcpStream` and its unread bytes to application code that
never enters `WireframeApp`. The change is implemented by issue
[#1031](https://github.com/leynos/wireframe/issues/1031).

## Date

2026-12-07.

## Context and problem statement

The client could only be built by dialling a `SocketAddr` itself:
`ClientBuildParts::connect` created a `TcpSocket`, and the only resulting
client type wrapped that socket in `RewindStream<TcpStream>`. The runtime was
already generic over `ClientStream`, but no public constructor accepted one,
and preamble callbacks were typed to `&mut TcpStream`. A caller with a
TLS-wrapped stream, a Unix socket, a tunnel, a stdio pipe, or an in-memory
duplex stream had no way to use the client.

Nor could either end leave framed mode. The client exposed only shared
accessors and a consuming `close`; there was no method that returned the
stream, still less the bytes `Framed` had read but not consumed. On the server,
the preamble success handler returned `io::Result<()>`, which meant "enter the
framed application" or "drop the connection". It received `&mut TcpStream`, so
it could not transfer ownership, and it never saw the bytes the preamble read
buffered.

Hotline is the motivating consumer. Sub-version 3 answers the handshake with
the same success bytes and then hands the connection to HTXF processing, whose
16-byte header is not framed like the control connection. mxd's transfer work
is not built yet, but when it is, the server must hand the stream over and a
Hotline client library must do the same on its side. mxd's current tests drive
the handshake over a bare `TcpStream` because no client type can take over an
existing stream or run in memory.

[RFC 0005](../rfcs/rfc-0005-negotiated-transport-entry-points.md) owns the
longer-term negotiated-transport contract. It already requires that a
caller-supplied setup receive an owned transport and that buffered bytes reach
the next phase exactly once, but its text described ownership as staying inside
the session throughout and did not say whether application-owned raw phases
were in scope.

## Decision drivers

- Let a caller run the client over any bidirectional byte stream without
  inventing a listener or a socket address.
- Preserve the exact read position when framed ownership ends: bytes already
  read from the peer must not be lost, duplicated, or reinterpreted.
- Let a server setup callback hand the accepted connection to application code
  without leaving the connection unaccounted, uncancellable, or torn down twice.
- Keep the existing TCP construction path, return type, error mapping, and
  tracing unchanged for current users.
- Preserve ADR 012's prepared-application boundary and ADR 014's connection
  accounting and shutdown contract for every framed connection.
- Keep the change additive where the language allows it.

## Options considered

### Option A: generic constructor plus an outcome-selecting callback (preferred)

Add a stream type parameter to the builder, defaulting to `TcpStream`, and a
`for_stream` selector that re-types the builder for a caller-supplied transport.
`connect_with` accepts the selected stream. A consuming `into_transport`
flushes, runs teardown, and returns the stream with the framing layer's unread
bytes. On the server, keep one success slot but let it hold either the legacy
callback or an outcome-returning callback. The outcome either enters the framed
application or hands the stream to a handler future that runs inside the
tracked connection task.

### Option B: erase the preamble stream to `&mut dyn ClientStream`

Taking a trait object would avoid a builder type parameter, but Rust trait
objects expose only the principal trait's methods. A caller could not use
`AsyncReadExt` and `AsyncWriteExt` on `&mut dyn ClientStream` without
re-abstracting those methods. It would also prevent a callback from calling
inherent methods on its concrete stream. Rejected: it trades type safety and
ergonomics for a smaller generic surface.

### Option C: type-check the callback stream at run time

Store the callback behind `Any` and downcast the stream in `connect_with`. This
keeps the four-parameter builder shape, but a mismatch becomes a panic at
connect time instead of a compile error. Rejected: the repository's public APIs
do not defer type errors to runtime.

### Option D: spawn the raw phase as an untracked task

The setup outcome could return the stream to a task the application spawns.
That is the simplest ownership transfer, but the connection would leave the
server's `TaskTracker`; `drained()` could resolve while the application still
owns the socket, and shutdown would not cancel it. Rejected: it breaks ADR
014's drain guarantee.

### Option E: model the raw phase as an initial pass-through session phase

RFC 0005's alternative is a session whose first phase is application-owned
bytes with a pass-through framer. That keeps one session abstraction, but it
requires the phase machinery RFC 0005 describes (phase transitions, write
barriers, reservation transfer) before the first consumer needs it. Deferred:
the RFC records it as the in-session answer; this ADR covers the setup-time
hand-over the motivating consumers need now.

| Topic                          | Option A | Option B | Option C | Option D | Option E |
| ------------------------------ | -------- | -------- | -------- | -------- | -------- |
| Compile-time stream match      | Yes      | No       | No       | Yes      | Yes      |
| Concrete stream methods usable | Yes      | No       | Yes      | Yes      | Yes      |
| Connection stays tracked       | Yes      | Yes      | Yes      | No       | Yes      |
| Bytes preserved exactly once   | Yes      | Yes      | Yes      | Yes      | Yes      |
| Requires the phase machinery   | No       | No       | No       | No       | Yes      |

_Table 1: Trade-offs for supplied transports and post-preamble hand-over._

## Decision outcome

Adopt Option A.

### 1. Client: supplied stream with an exact read position

`WireframeClientBuilder` gains a trailing stream type parameter, defaulting to
`TcpStream`. `for_stream::<W>()` re-types the builder for a caller-supplied
`W: ClientStream`; it must be called before preamble callbacks are registered,
because a callback is typed for the stream it reads from. A builder in its
default `TcpStream` state keeps the existing `on_preamble_success`,
`on_preamble_failure`, and `connect(addr)` behaviour unchanged. `connect_with`
accepts exactly the builder's selected stream type.

The construction path is shared. `connect(addr)` opens a `TcpStream` and then
calls the same preamble exchange and framing setup as `connect_with`. The TCP
path keeps its `client.connect` span with `peer.addr`; the supplied path emits
the same span name with `transport = "supplied"` because there is no address to
report. Socket options apply only to the TCP path.

`into_transport` consumes the client and returns `(stream, unread_bytes)`.
Before releasing the stream it flushes every frame the codec has already
encoded, so a peer that reads the raw phase sees all accepted outbound bytes
first. It then runs the registered teardown hook exactly as `close` does; the
connection itself stays open, and the caller owns the protocol boundary from
that point. The unread bytes are in wire order: bytes already buffered by
`Framed` come first, followed by any preamble leftover the framing layer has
not read. The default client decoder classifies the buffered prefix before
decoding it, so an incomplete frame stays in `Framed`'s read buffer instead of
being consumed into decoder state and lost at hand-over; a custom decoder that
consumes part of a frame without delivering it cannot return those bytes. A
flush failure returns `ClientError` after teardown and drops the transport,
because it cannot be handed over with a known write position.

### 2. Server: one success slot, two callback forms

The server keeps a single success slot so last-registration-wins behaviour is
unchanged. The slot holds either the existing `io::Result<()>` callback or a new
`io::Result<PreambleOutcome>` callback registered with
`on_preamble_decode_outcome`. `PreambleOutcome::Framed` is the default and
means the same as the legacy `Ok(())`; an `Err` rejects the connection through
the existing logging and metric path.

`PreambleOutcome::Handover` carries a `RawConnectionHandoff`: a runner that
takes the owned `TcpStream` and the exact unread bytes and returns a `'static`
future, plus a separate one-shot asynchronous teardown. The connection task
awaits the runner inside the same tracked task, while the `ActiveConnection`
guard acquired at accept time is still held. The application therefore owns the
stream but not the accounting:

- the connection stays counted while the runner and the teardown run;
- server shutdown races the runner against the worker stop token and drops it;
  the teardown is still awaited;
- `drained()` resolves only after both the runner and the teardown finish;
- a caught runner panic runs the teardown once and is then re-raised so the
  existing task supervision counts it once;
- the guard is dropped exactly once.

A handed-over connection never enters `PreparedApp`, so the application's
`on_connection_setup` and `on_connection_teardown` hooks do not run for it. ADR
012's prepared-application boundary and ADR 014's shutdown and accounting
guarantees are unchanged for framed connections; the raw phase sits under the
same accept-time guard and tracker but outside the framed runtime. If setup
never produces a hand-over — a decode failure, a cancelled stop, or a rejection
error — no raw-phase teardown is owed: the rejection path closes the stream and
releases the accept-time guard exactly once.

### 3. Deviations from the incorporated plan

The incorporated plan proposed names and shapes that the implementation
adjusted; the behaviour it specifies is preserved:

- The builder selector is `for_stream`, not `for_transport`, matching the
  builder's existing stream type parameter and its `AsyncRead + AsyncWrite`
  contract. `connect_with`, `into_transport`, and the TCP defaults keep the
  plan's construction and ownership model.
- `into_transport` returns `Vec<u8>` for the unread bytes rather than
  `bytes::Bytes`. The bytes are copied out of `Framed`'s read buffer and the
  rewind suffix, so an owned `Vec` makes that copy explicit and keeps the
  public return type independent of an internal buffer type.
- The outcome callback is `on_preamble_decode_outcome`, returning
  `PreambleOutcome`, rather than `on_preamble_setup` and
  `PreambleSetupOutcome`. It shares the existing success slot and the
  decode-callback naming family, and selects the outcome after the preamble
  decode.
- The callback receives `&mut TcpStream`, not a write-only view. The broader
  stream reference preserves the legacy callback shape and lets a callback
  inspect bytes coalesced with the preamble; a write-only view would hide them.

The separate awaited teardown, the runner hand-off, accounting, cancellation,
and drain supervision are implemented as the plan describes.

## Consequences

### Positive

- The client runs over TLS streams, Unix sockets, tunnels, pipes, and in-memory
  duplex streams with no TCP socket or listener.
- A protocol can leave framing at a caller-chosen boundary without losing or
  duplicating buffered bytes.
- The server can serve one-shot or raw-phase connections without breaking
  active-connection accounting, cancellation, or drain observation.
- Existing TCP construction, preamble callbacks, and error mappings keep
  working.

### Negative

- `WireframeClientBuilder` gains a type parameter defaulting to `TcpStream`, so
  existing annotations and callbacks keep their meaning; supplied-stream users
  must remember to call `for_stream` before registering callbacks.
- `PreambleOutcome` and `RawPhaseHandler` are new public types whose ownership
  rules callers must follow.
- The server's success slot is an internal enum, so a future third callback
  form must extend it rather than add a parallel slot.

## Rejected shortcuts

- Do not copy buffered bytes into a hidden second buffer: the stream and its
  unread bytes must be the only copy.
- Do not hand the stream to a task outside the tracker: that would let
  `drained()` resolve before the application stopped using the socket.
- Do not put teardown inside the droppable runner future: shutdown cancels
  that future, so the hand-off carries a separate teardown that is awaited
  after completion, failure, cancellation, and a caught panic.
- Do not let `connect_with` accept a stream type other than the builder's
  selected type: the mismatch is a compile-time error.
- Do not change the legacy success callback or the bincode preamble wire
  format.

## Migration plan

The change is additive. The builder's new trailing type parameter defaults to
`TcpStream`, so existing `connect`, preamble callbacks, and `close` keep their
behaviour and return types. Applications that need supplied transports opt in
with `for_stream` and `connect_with`; applications that need a raw phase opt in
with `on_preamble_decode_outcome`. No migration guide is required, but the
users' guide gains a section for each opt-in.

## Verification

- A client request and reply complete over `tokio::io::duplex` with no TCP
  socket.
- A client preamble callback that reads past the server's acknowledgement
  returns the extra bytes; `into_transport` returns them before any bytes that
  remain unread in the stream, and reading the recovered stream continues at
  the exact wire position.
- A partial frame polled into the framing buffer comes back from
  `into_transport` exactly once.
- A server outcome sends application code the stream and the post-preamble
  bytes, which arrive exactly once.
- While a raw-phase handler owns the stream, the active-connection gauge stays
  raised; cancellation by server stop lowers it exactly once, the handler's own
  teardown runs once, and `drained()` resolves.
- `PreambleOutcome::Framed` still reaches the configured application.
- Existing preamble, client, shutdown, and lifecycle suites pass unchanged.

## References

- [RFC 0005: negotiated transport entry points](../rfcs/rfc-0005-negotiated-transport-entry-points.md)
- [ADR 012: prepared application templates and connection-local runtimes](adr-0012-prepared-application-templates-and-connection-local-runtimes.md)
- [ADR 014: server shutdown ownership and terminal observation](adr-0014-server-shutdown-ownership-and-terminal-observation.md)
- [Issue #1031](https://github.com/leynos/wireframe/issues/1031)
- [Issue #1018](https://github.com/leynos/wireframe/issues/1018)
- [Hotline handshake consumption and failures](https://github.com/leynos/hotline-protocol-docs/blob/44ee0e56fce90a1f549c6a1e46e5b71fa1e52c7d/docs/protocol/session-transport-contracts.md#handshake-consumption-and-failures)
- [Hotline HTXF connection header and dispatch](https://github.com/leynos/hotline-protocol-docs/blob/44ee0e56fce90a1f549c6a1e46e5b71fa1e52c7d/docs/files-and-transfers/transfer-contracts.md#htxf-connection-header-and-dispatch)
