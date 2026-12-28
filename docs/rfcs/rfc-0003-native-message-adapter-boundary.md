# RFC 0003: Native message adapter boundary

- Status: proposed
- Scope: replace mandatory `Envelope` mapping with a typed boundary between
  native frames, application operations, and native replies.
- Implementation prerequisite: none. Co-design with RFCs 0004 and 0008; those
  links describe later integration and validation, not prerequisites to define
  this contract.

## Problem

A protocol's route, correlation token, channel, kind, and reply context need
not match Wireframe's route and correlation fields. mxd maps its native 20-byte
Hotline header through `route_id_for(header.ty)` and a bincode `Envelope`, then
unwraps the envelope to encode. This works but makes native applications
translate protocol semantics into framework-shaped messages.

Magitek's proposed bounded Agent Client Protocol (ACP) client adds a second
consumer boundary: newline-delimited JSON (JSONL), bilateral JSON-RPC requests,
notifications, and byte-preserving proxy inspection. Its
[pinned design](https://github.com/leynos/magitek/blob/bfef49cbf10912ccf8ed246d4760bbb21f96c01b/docs/magitek-design.md)
requires reusable framing and accounting without adopting a server router or a
second protocol engine. These are requirements, not implemented capabilities.

## Contract

The session first feeds bounded bytes to a decoder implementing the bounded
framing contract. RFC 0006 may supply reusable primitives but is not a
prerequisite: adapters may supply their own decoder. Only complete native
`Frame` values cross this boundary; the decoder retains incomplete bytes and
owns bounded recovery/resynchronization. The adapter receives one such frame
and connection-local context, then returns bounded actions: dispatch with
opaque reply context; send control output; complete without output; close; or
request recovery. Application completion returns the opaque context. The
adapter maps zero, one, or many native frames. Inbound and outbound frame types
may differ. Envelope conversion is an optional example with no privileged
runtime path and no compatibility obligation.

Each `Dispatch` action creates its own independently owned reply context and
operation ticket, so multiple dispatches from one frame cannot alias a mutable
context. A control action has no dispatch ticket or reply context; its output
still has the acceptance and accounting lifecycle in RFC 0004. Each operation
context is consumed once by completion or explicitly settled on cancellation,
timeout, recovery, or terminal close. Cancellation is a terminal outcome, not
an illegal drop; any still-retained allocation keeps its RFC 0007 reservation.
Errors distinguish malformed input, adapter failure, application failure,
resource exhaustion, and transport termination. Successful no-reply is not an
error. Core owns dispatch, cancellation, and context accounting; the adapter
owns protocol-field meaning; the application owns domain semantics. Core has no
protocol-name branches. Already-parsed message-stream routing is optional and
lower priority than raw negotiation and native framing.

The opaque reply context returns to the adapter at application completion; it
is not a handler-visible API. Connection-local context supplied to a handler is
a separate concern. Preserve the scoped connection view from #1014.[^1]

## Native types and reusable boundaries

The public boundary must not require `Envelope`, `PacketParts`, bincode traits,
a numeric route, or `Option<u64>` correlation. Associated types or equivalent
typed adapters must support independent received-frame, transmitted-frame,
request, completion, and reply-context types. A frame may carry headers,
multiple byte spans, retained delimiters, or a typed message rather than one
mandatory payload slice. Borrowed inspection and shared immutable storage must
not force a copy or erase the allocation's reservation. Metadata and opaque
context also have finite byte and item charges.

Wire correlation belongs to the adapter and remains distinct from a local
operation ticket. Preserve string versus numeric identifiers, missing versus
explicit null fields, and bounded extension data; the protocol profile decides
which forms are legal. Do not hash or cast native identifiers into a universal
integer. Scope matching by connection generation and request direction so
simultaneous requests from opposite peers cannot alias. Replies and
notifications must not acquire a fabricated reply obligation or stream
terminator. Adapter state, pending correlations, identifiers, and retired-ID
history all remain bounded; framework-generated tickets never wrap into reuse.

Offer framing and reservation APIs independently of `WireframeServer`,
`WireframeApp`, route registration, and the default client. A standalone
consumer may own JSON-RPC correlation and ACP sessions while using only those
primitives or the RFC 0004 driver. Exactly one component owns semantic dispatch
and pending replies on a given path. A bounded transport feeding an unqualified
SDK queue does not establish a bounded end-to-end connection.

Keep raw frame delimitation separate from admitted semantic decoding. The
session owner performs only bounded capture and state transitions. Expensive
parsing or schema conversion uses admitted work with finite queued/running jobs
and charged results; RFCs 0004 and 0007 define progress and ownership. An
ingress ordinal precedes concurrent decoding, and bounded reordering restores
source order before order-sensitive adapter decisions. JSON syntax, duplicate
keys, capabilities, permissions, and ACP event watermarks remain external
adapter or application policy, not core protocol branches.

## Alternatives

Packing metadata into payload hides reply context and defeats independent
accounting. Duplicating a server runtime in each adapter prevents reuse of
Wireframe dispatch. A universal message type erases peer distinctions.

## Acceptance

A Hotline toy preserves native header and correlation through a reply without
bincode; Modbus preserves transaction/unit identifiers; PostgreSQL preserves
tagged reply context. The mandatory ACP toy in RFC 0008 preserves string and
numeric IDs, notifications, extension fields, and raw permitted frame bytes. It
uses different inbound/outbound types and exercises a standalone consumer
without a mandatory envelope or server application. External examples compile
using public APIs only. Generated action, completion, and cancellation traces
must prove each dispatch context settles exactly once, including recovery and
close races, while outstanding ownership retains its charge.

Consumer fixtures also establish these observable outcomes:

- A Modbus reply changes the function code by setting its high bit and returns
  an exception code; the Domain Name System (DNS) fixture sets the
  query/response (QR) bit and response code (RCODE); memcached binary changes
  magic `0x80` to `0x81` and status. These reply fields differ from the
  request. DNS and memcached also assert that the handler sets status
  independently of the payload.
- An ACP trace sends a server-originated JSON-RPC request with an identifier
  from a per-connection counter, then replies to a client request whose
  identifier has the same numeric value. The identifiers come from independent
  sources and neither is rewritten. ACP notifications remain identifier-free.
- A Modbus fixture treats transaction identifiers `0` and the maximum `0xFFFF`
  as present correlation tokens.
- An ACP response with an unknown identifier is consumed without dispatch or
  output, completes normally, produces no warning-level log or fabricated
  terminator, and processes the next valid frame normally.
- An end-to-end Modbus fixture asserts which connection and native-request
  fields reach the handler and how they reach a correctly addressed native
  reply. The accepted design must enumerate handler-visible connection
  identity, peer metadata, consumer-owned setup value, and native-request
  fields. Check the scoped connection view from #1014 alongside the native
  request declaration.[^1]

mxd pins wireframe v0.3.0. Its codec illustrates the workaround: the decoder
converts the native header through `Envelope` and bincode; its encoder unwraps
and re-parses the payload; `frame_payload` and `wrap_payload` are identity
functions.[^2] This motivates a generic native boundary; it does not define
normative Hotline semantics, which remain in the protocol documentation.[^3]

## Conceptual operations and invariants

Names below describe the contract, not compiled API. An implementation can use
associated types or an enum if it preserves these properties:

- `decode(frame, session) -> Vec<Action<Request, ReplyContext>>` consumes one
  complete native frame. The vector is bounded by the configured per-frame
  action limit before allocation or dispatch. A per-frame limit alone does not
  bound aggregate action storage across connections, so the adapter reserves
  its action count from the shared budget in RFC 0007 before it allocates or
  dispatches. `Dispatch` owns request data and reply context; `SendControl`
  owns a native control value; `Complete` has zero or more bounded outputs;
  `Close` specifies graceful or immediate termination. The adapter is one
  source of that request among several: RFC 0004 lets an application handler,
  and any task holding the session's handle or identifier, request the same
  close.
- `encode(reply_context, completion) -> bounded native frames` consumes reply
  context exactly once. Context cannot be cloned or silently dropped; abort,
  timeout, recovery, and terminal close explicitly settle it. Cancellation
  remains a distinct terminal outcome. Reservations release only when the
  represented ownership ends, including copies held by outstanding work.
- Invalid action combinations (dispatch after close, control send without a
  live session, duplicate completion, or context from another session) are
  rejected as adapter contract errors. They do not panic or become peer decode
  errors.

The adapter runs on the session owner from RFC 0004. It does not retain a
borrow of the input buffer across asynchronous dispatch. Framework accounting
charges owned context and output; adapter-provided sizes are checked rather
than trusted. Route selection is an adapter result, not an implicit numeric
cast. Encoding must use reserved bounded storage, not allocate an unrestricted
representation and check its size afterwards.

## mxd migration example

At mxd commit `ff8df8d77f9d8a910d7cd209dacca44976e07cd7`,
`src/wireframe/codec/frame.rs` handles native 20-byte headers, maps `header.ty`
through `route_id_for`, and translates with a bincode `Envelope`. The proposed
adapter lets this codec return the Hotline message type and correlation token
directly. Its inbound-series reassembly and configured bounds remain a
session/protocol policy; RFC 0007 determines which accounting primitives can
replace or complement that code.
[ADR 0025](../adrs/adr-0025-defer-stateful-message-assembler-classification.md)
records why the shipped payload-only `MessageAssembler` cannot classify
markerless fragments from connection-local series state; the RFC 0007
[markerless fixture](rfc-0007-budgets-scheduling-and-assembly.md#markerless-assembly-fixture)
defines the proposed acceptance criterion. This is evidence for a generic
native boundary, not a Hotline-specific core API.

## Implementation outcome

Roadmap item 21.1.1 implements this boundary for Hotline and Modbus TCP. The
public contract is `wireframe::adapter`: `NativeFraming`, `NativeDecoder`,
`NativeEncoder`, `FrameLimits`, `NativeAdapter`, `NativeHandler`,
`NativeRequestContext`, `Action`/`ActionSink`, `OutboundSink`, `Operation`,
`OperationTicket`, `Disposition`, `CloseMode`, `AbandonCause`, `NativeApp`,
`PreparedNativeApp`, `NativeLimits` and the typed error families. The
`#[non_exhaustive]` action and error enums leave room for the recovery action,
resource accounting and unsolicited output that later roadmap items add.

The unpublished `crates/wireframe-toys` crate holds every protocol-specific
type. Its Modbus TCP and Hotline toys expose the same public `NativeAdapter`
API and are hosted by one `WireframeServer` accept loop through `NativeApp`.
Both have runnable binaries and hand-authored fixtures that never use the toy
encoder:

- `FX-MB-01` to `FX-MB-08` cover read and write replies, an exception whose
  function code differs from the request, illegal address and quantity,
  boundary transaction identifiers, handler-visible fields recorded by an
  observer, malformed input closing the connection with a warning, and
  coalesced and split requests.
- `FX-HL-01` to `FX-HL-07` cover the handshake, direct reply versus server
  notification with equal-valued independent identifiers, boundary identifiers,
  an unmatched reply consumed without output or warning, an unknown type with
  handler-chosen status and field 100, and malformed size words or
  fragmentation closing the connection.

The five consumer-fixture outcomes are covered as follows: Modbus's changed
function code and exception status map to the first and second bullets above;
Hotline's reply and notification identifiers come from independent sources and
are neither rewritten (`FX-HL-03`); Modbus transaction identifiers zero and
`0xFFFF` are present tokens (`FX-MB-05`, plus property tests over the full
`u16` and `u32` ranges); a reply-marked Hotline frame is consumed silently
(`FX-HL-05`); and `FX-MB-06` asserts the documented connection and
native-request fields. ADR 034 records the per-protocol handler-visible table,
which settles the native-request half of issue #1014 while the envelope field
set stays open.

Settlement is checked at three levels: Kani harnesses on the production ledger,
a `proptest` model oracle over longer traces and capacities, and driver
fault-script tests that count completion, abandonment and drop for every reply
context. The Kani harnesses assert the exact issue and settle transitions, the
returned ticket, the model's outcome and error class, and the state before and
after `close`, against the abstract model with a symbolic runtime limit and a
symbolic ledger generation, and each named mutation was observed to fail its
harness. `verus/native_settlement.rs` proves the unbounded trace theorem on an
independent model with a stated abstraction function and no trusted proof
annotations; its link to production is the Kani and property checks named in
its header. The driver counts bytes a decoder consumes into its own state
toward the inbound cap and treats end of stream with a frame in progress as
malformed, so the decoder retaining incomplete bytes in this section's contract
cannot bypass the cap.

Still owned by later roadmap items: recoverable decode and a recovery action
(21.1.2), reserved bounded encode storage and byte budgets (21.2.1), the
full-duplex driver with deadlines, push and cancellation recovery (21.2.2), and
the PostgreSQL, DNS and ACP fixtures (21.3.3, 21.7.2, 21.8.7). A memcached
fixture remains unassigned to a roadmap item.

## Staging and decisions

### Accepted dispatch boundaries (2026-12-23)

The maintainer accepted the following boundaries for the initial adapter. The
rest of this RFC remains proposed. Prototype alongside the RFC 0008 foundation
and integrate with RFC 0004. Bound dispatches per frame and in aggregate. The
ACP toy rejects batches.

- Synchronous inspection can borrow without blanket concurrency bounds.
  End the input borrow before asynchronous dispatch. Transfer owned typed
  requests or charged shared views without an object serialization round trip.
- Require `Send` for state held across suspension by a movable session,
  including adapter state, opaque reply context and scoped handler futures. A
  scoped future may borrow the connection view. Independently spawned work
  requires a `Send + 'static` future and result, with owned inputs. Require
  `Sync` where concurrent shared access needs it. Standalone synchronous codecs
  inherit no executor bounds.
- Keep each opaque reply context in a bounded driver record keyed by
  generation and operation ticket. The handler owns the request and sees only a
  read-only cancellation signal for that operation. Session shutdown can signal
  all children. Cancelling one operation leaves siblings alone.
- The driver serializes terminal decisions. Commit completion once or fence
  the ticket and explicitly settle cancellation, timeout, recovery, failure or
  close. Reject late results without encoding a second reply. Graceful close
  drains eligible work until its deadline. Immediate close or expiry stops
  waiting for cooperation. Drop scoped futures or abort and reap asynchronous
  jobs. Report incomplete cleanup for workers that outlive close. Never restart
  a partial write from byte zero.
- Charge retained backing capacity once until its last owner releases it.
  Charge each view separately for metadata. Reserve before copying. Never
  export a raw owning handle that could outlive its reservation. Logical
  settlement alone releases no live storage or running worker capacity.

Use compile-pass and compile-fail fixtures for scoped and spawned work.
Generate cancellation and completion races, including panic, generation reuse
attempts, a stalled handler and a worker that survives close. Check one
settlement, no duplicate output and conservation of charges.

Risks include making context too opaque to inspect in diagnostics and making
native borrowing impossible for zero-copy users. Provide safe debug metadata
and owned/shared byte handles without exposing private driver internals.

Exercise identity, peer address, accepted preamble and typed setup state in the
Modbus fixture. The protocol declaration supplies request fields. Keep opaque
reply context private throughout.

Supersede the mandatory-envelope assumptions in ADR 004 and ADR 005; preserve
useful codec/serializer implementations only where they remain simpler than the
new native path. Update affected codec, packet, correlation, envelope, and
serializer APIs together with migration examples and compile-time tests. No new
shared crate or Magitek production dependency is required by this RFC.

[^1]: [Issue #1014](https://github.com/leynos/wireframe/issues/1014).
[^2]: mxd pins wireframe v0.3.0;
      [`src/wireframe/codec/frame.rs`](https://github.com/leynos/mxd/blob/ff8df8d77f9d8a910d7cd209dacca44976e07cd7/src/wireframe/codec/frame.rs)
      and [`src/wireframe/handshake.rs`](https://github.com/leynos/mxd/blob/ff8df8d77f9d8a910d7cd209dacca44976e07cd7/src/wireframe/handshake.rs)
      are pinned at `ff8df8d`; the codec demonstrates the envelope round trip
      and the callbacks write handshake replies directly to `TcpStream`.
[^3]: Hotline protocol documentation,
      [reply semantics](https://github.com/leynos/hotline-protocol-docs/blob/44ee0e56fce90a1f549c6a1e46e5b71fa1e52c7d/docs/protocol/protocol.md#4-reply-semantics)
      and
      [transaction IDs, reassembly, and correlation](https://github.com/leynos/hotline-protocol-docs/blob/44ee0e56fce90a1f549c6a1e46e5b71fa1e52c7d/docs/protocol/session-transport-contracts.md#transaction-ids-reassembly-and-correlation).
