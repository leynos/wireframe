# RFC 0005: Negotiated transport entry points

- Status: proposed
- Scope: establish and transition connections while preserving buffered bytes
  and transport ownership.
- Depends on: RFCs 0003 and 0004; RFC 0008 will validate the boundary. Setup
  semantics may be co-designed before the duplex driver lands.

## Problem

Protocols may speak first, negotiate capabilities, upgrade to TLS, or move from
untagged startup to tagged frames. External setup works today, but direct
socket writes in handshake hooks can split writer ownership. Replacing a
decoder after it has buffered bytes can lose or misclassify peer data.

Magitek also needs already-established protocol streams, including separate
child-process input/output handles. Basic transport substitution must not
require a TCP accept loop, a Wireframe preamble, or a negotiated upgrade.

## Contract

Listener or caller-supplied setup receives an owned transport and peer
metadata; it returns rejection or owned I/O plus session metadata and initial
phase. An established phase may be an application-owned raw byte stream that
receives the exact unread bytes. This setup-time hand-over to an owner outside
the session is in scope and is implemented by ADR 0027; an in-session phase
transition is a separate, explicit action after a confirmed writer flush
barrier. It transfers unread bytes, phase state, and peer identity atomically.
A framed session retains ownership of its reader, writer, cancellation, and
tasks. Buffered bytes reach the new phase exactly once. Consumed bytes cannot
be reinterpreted. The existing reservation for unread bytes transfers to the
new phase without double-counting and remains charged until its ownership ends
through consumption, rejection, abort, timeout, cancellation, or close.
Retained shared views keep their allocation charge under RFC 0007. Setup bounds
bytes, time, rounds, and cancellation.

`Reject` carries a consumer-typed reason when setup recognizes a
protocol-specific rejection. The consumer may use that reason to select a
reason-dependent reply or send no reply. Wireframe defines no protocol-specific
rejection codes. Framework failures such as timeout, transport I/O failure,
size limit, and malformed encoding remain distinct from consumer reasons;
callers can classify them without parsing strings or inspecting an embedded I/O
error. Setup replies are best-effort: shutdown or cancellation may abandon a
reply before it is written.

First priority is raw stream setup: an already-established stream, server-first
greeting, client-first startup, TLS handoff, and in-band phase changes.
Adapting an existing parsed stream/sink is a lower-priority optional connector
and preserves message kinds and limits. Core provides setup mechanics, not TLS
policy, authentication, process ownership, or protocol state machines.

## Supplied transport parts

Accept either an owned bidirectional byte stream or independently typed
`AsyncRead` and `AsyncWrite` halves under the first Tokio integration. Their
concrete types need not match. The caller owns runtime selection and supplies
transport identity plus optional, separately observed lifecycle evidence. The
session takes exclusive protocol read/write ownership. The same bounded framer
and duplex actor must work over in-memory streams, stdio-style pipes, Unix
sockets where available, and TCP without a protocol-specific core branch.

Declare transport buffering, flush, half-close, cancellation, and error
semantics in the adapter profile. Hidden transport buffers or message queues
must participate in accounting or form an explicit, qualified exclusion; an
`AsyncRead` implementation alone proves no boundedness guarantee. Stderr,
hook-control events, process exit, and process termination remain separate host
channels and authority. They must not enter protocol stdin or compete for its
only reader. This entry point is usable without the later upgrade machinery.

A replacement attachment is not automatically a continuation of the old
protocol generation. This RFC supplies no durable replay, acknowledgement,
reattachment, or exactly-once command execution. A supervisor retaining an
agent's stdout must separately account for consumed input and uncertain
outbound publication before claiming continuity. Otherwise use a new generation
and preserve RFC 0004's outcome uncertainty; never replay prompts implicitly.

## Implementation outcome: setup-time hand-over (2026-12-07)

[ADR 0027](../adrs/adr-0027-supplied-client-transports-and-post-preamble-handover.md)
answers the ownership question this RFC left open for setup. Two entry points
are shipped:

- On the client, `WireframeClientBuilder::for_stream` selects any
  `AsyncRead + AsyncWrite + Unpin` stream, `connect_with` runs the framed
  client over it, and `WireframeClient::into_transport` flushes accepted
  frames, runs teardown, and returns the stream with the unread bytes it
  buffered in wire order. The default client decoder leaves every incomplete
  frame in that buffer; a custom decoder that consumes part of a frame cannot
  return those bytes.
- On the server, `WireframeServer::on_preamble_decode_outcome` accepts a
  callback returning `PreambleOutcome`. `PreambleOutcome::Framed` continues
  into the prepared application; `PreambleOutcome::Handover` passes the owned
  `TcpStream` and the unread bytes to a `RawPhaseHandler` paired with a
  separate one-shot teardown. The runner and teardown run inside the tracked
  connection task, so the connection stays counted, server shutdown cancels the
  runner, `drained()` waits for both, and teardown runs once after completion,
  failure, cancellation, or a caught panic.

A handed-over connection never enters `PreparedApp`; the application's
setup/teardown lifecycle hooks do not run for it. That is the setup-time
hand-over this RFC now treats as in scope, and it supplies the mechanism the
raw-stream consumer criterion in the acceptance section requires. The named HTTP
`CONNECT`/`Upgrade`, SOCKS5, FTP, and PostgreSQL `CancelRequest` consumer
fixtures are not part of this change and remain open. The alternative from
"Staging, trade-offs and open decisions" — modelling the raw phase as an
in-session initial phase with a pass-through framer — remains future work for
protocols that need in-band transitions after framing has started.

## Alternatives

An external listener may finish simple handshakes before Wireframe accepts the
stream. It cannot own later in-band transitions. Flattening parsed messages
into bytes erases boundaries; reopening a socket loses session state.

## Acceptance

Scripted peers cover both greeting directions, coalesced handshake and first
message, positive/negative upgrade, flush order, rejection, timeout, and
cancellation. No byte is lost, duplicated, or replayed across a phase change.
The mandatory RFC 0008 ACP toy also runs over separate supplied halves without
negotiation or a TCP-only harness, with diagnostics and lifecycle kept
separate. A WebSocket parsed-stream bridge is an optional example, not a
condition for raw setup support. Generated transition, short-write,
cancellation, and timeout traces prove reservation transfer is never
double-charged or released twice.

Consumer fixtures also establish these observable outcomes:

- HTTP `CONNECT` and `Upgrade`, SOCKS5 relay, and FTP data-connection fixtures
  hand the application the raw stream and exact unread bytes. The connection
  remains counted while the application owns it; server stop cancels the raw
  phase, and teardown runs once. A PostgreSQL `CancelRequest` fixture also
  covers one-shot setup that ends without entering the framed application.
- A SOCKS5 "no acceptable methods" fixture writes a bounded refusal and then
  closes. A separate policy-rejection fixture writes zero bytes and closes.
  Neither emits an error-level log or handler-error metric; metrics distinguish
  these policy outcomes from injected setup faults (issue #1023).[^1]
- A PostgreSQL `SSLRequest` fixture consumes its fixed eight-byte raw header
  without a bincode type, preserving any unread bytes for the next phase.
- MySQL negotiated capability flags and PostgreSQL startup parameters are
  readable by application handlers as session metadata, or as a consumer-owned
  value derived from it. End-to-end fixtures assert the observed values without
  requiring core to interpret protocol-specific fields (issue #1015).[^2]

mxd pins wireframe v0.3.0 and writes handshake replies directly to `TcpStream`
from callbacks; this is motivating workaround evidence, not the setup contract
or normative Hotline semantics.[^3] The pinned Hotline documentation records
handshake rejection and transfer hand-off outcomes separately.[^4]

## Transition semantics

Conceptually, setup returns `Reject(error)` or
`Established(transport_parts, metadata, phase, prefetched_bytes)`. Setup may
read ahead only within its configured bounds. Bytes setup itself consumed to
complete the handshake are gone and are never replayed; only the unread bytes
it prefetched are returned, with their RFC 0007 reservation, rather than kept
in a hidden second buffer. The session consumes those prefetched bytes exactly
once, before or as part of the first phase. A phase transition is requested by
the current adapter and committed by the session writer after all earlier bytes
flush. The transition result contains the new phase parser and unread bytes.
Only the session commits it. At request time the session inserts a writer-owned
barrier. All already-encoded earlier frames must flush before the barrier.
Accepted but not-yet-encoded operations are cancelled and their contexts
settled; they are never encoded under the new phase. Still-running work retains
its reservations until release. This cancellation rule prevents a barrier
waiting on a handler whose completion depends on post-upgrade input. The
adapter receives cancellation outcomes and may explicitly retry eligible
unsubmitted work under the new phase as new operations. Concurrent transitions,
transition after close, or partial-write crossing the barrier are contract
errors and terminate.

TLS is an opaque transport handoff: the API states who owns the secured stream
and peer identity, but does not make a TLS library or authentication policy a
Wireframe protocol dependency. Setup callbacks cannot write around the session
writer after ownership has transferred. Cancellation at every setup round
closes owned transport and releases relinquished buffered-byte ownership.
Unrecognized or excess setup bytes fail within configured bounds.

## Staging, trade-offs and open decisions

First expose supplied transport parts through RFC 0004. Then prove raw byte
setup with server-first and client-first toys in RFC 0008, followed by a
flush-barrier transition and TLS-style wrapper test. Parsed-stream connectors
can follow when needed; their types must keep message boundaries and provide
backpressure. Decide whether transition tokens are statically typed or use a
closed phase enum. A type-erased phase graph risks obscuring ownership and
errors.

Open question: how does an in-session application-owned raw phase preserve the
session's exclusive read/write ownership? ADR 0027 resolves this for setup-time
hand-over: the raw phase runs instead of the framed application, in the tracked
connection task, so no second reader or writer exists. In-session transitions,
where a framed session gives way to a raw phase, still need the same resolution
against ADR 0012's prepared-app, setup-state, and teardown boundary and ADR
0014's connection accounting and server-stop contract; those ADRs own the
current lifecycle rules, not this RFC.[^5] Resolve conflicts through an ADR
decision before implementation, without introducing competing readers or
writers.

The key risk is upgrading with bytes already prefetched by a codec. The
contract therefore transfers the actual unread buffer and forbids hidden second
readers. Existing bincode preamble handling, including an interim server API
that pairs a decoder with a typed rejection handler, is an example, not the
required generic setup abstraction. Revisit ADR 010's transport/frame boundary
and ADR 012's prepared-app boundary when implementing this RFC; breaking
replacement is allowed.

[^1]: [Issue #1023](https://github.com/leynos/wireframe/issues/1023).
[^2]: [Issue #1015](https://github.com/leynos/wireframe/issues/1015).
      [ADR 029](../adrs/adr-0029-carry-the-decoded-preamble-into-the-connection-context.md)
      records the interim hand-off of the decoded bincode preamble to protocol
      hooks; it does not satisfy this criterion for application handlers.
[^3]: mxd pins wireframe v0.3.0;
      [`src/wireframe/codec/frame.rs`](https://github.com/leynos/mxd/blob/ff8df8d77f9d8a910d7cd209dacca44976e07cd7/src/wireframe/codec/frame.rs)
      and [`src/wireframe/handshake.rs`](https://github.com/leynos/mxd/blob/ff8df8d77f9d8a910d7cd209dacca44976e07cd7/src/wireframe/handshake.rs)
      are pinned at `ff8df8d`; the callbacks directly write replies to
      `TcpStream`.
[^4]: Hotline protocol documentation at `44ee0e5`,
      [captured handshake boundaries](https://github.com/leynos/hotline-protocol-docs/blob/44ee0e56fce90a1f549c6a1e46e5b71fa1e52c7d/docs/protocol/session-transport-contracts.md#captured-handshake-boundaries)
      and
      [handshake consumption and failures](https://github.com/leynos/hotline-protocol-docs/blob/44ee0e56fce90a1f549c6a1e46e5b71fa1e52c7d/docs/protocol/session-transport-contracts.md#handshake-consumption-and-failures).
[^5]: [ADR 0012](../adrs/adr-0012-prepared-application-templates-and-connection-local-runtimes.md)
      and
      [ADR 0014](../adrs/adr-0014-server-shutdown-ownership-and-terminal-observation.md).
