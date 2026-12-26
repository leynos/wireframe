# ADR 0002: Streaming requests and shared message assembly

## Status

Proposed (2025-12-12)

Amended by ADR-0033 (2026-12-23), pending acceptance. See
[Amendments](#amendments).

## Deciders

- Wireframe maintainers

## Context

Wireframe already provides protocol-agnostic support for streaming responses
(`Response::Stream`) and multi-packet responses, with back-pressure emerging
from the connection actor’s ownership of the outbound write loop.[^streaming]
Wireframe also has a protocol-agnostic fragmentation and reassembly layer that
can transparently reconstruct logical messages before routing.[^fragmentation]

Downstream protocol implementations still end up writing substantial bespoke
plumbing for large inbound messages and multi-frame requests:

- inbound request payloads must be fully buffered and reassembled before
  dispatch, even when a handler could process the body incrementally;
- many protocols share similar “fixed header + total size + per-frame chunk
  size + continuation frames” patterns, but each crate re-implements the
  buffering, limit enforcement, and continuity checks; and
- memory limits and early-abort policies are often pushed into each protocol
  crate, leading to inconsistent back-pressure and denial-of-service (DoS)
  behaviour across the ecosystem.

This is in tension with Wireframe’s 1.0 philosophy: provide a protocol-agnostic
“duplex frame highway” where cross-cutting hardening and ergonomics are solved
centrally, with clear extension points for protocol-specific
rules.[^philosophy] The production resilience guidance also emphasizes explicit
resource caps, timeouts, and early termination at the framework layer, rather
than ad hoc per-protocol handling.[^hardening]

## Decision

Wireframe will add first-class, protocol-agnostic support for streaming
requests and shared multi-frame message assembly. The design is additive and
opt-in: existing handlers and protocols continue to work unchanged.

### 1) First-class streaming request bodies

Wireframe will expose a handler-facing request shape that can separate metadata
from the payload, so handlers can choose between buffered and streaming
consumption.

The handler-facing shapes are:

```rust,no_run
use bytes::Bytes;
use futures_core::stream::Stream;
use std::{pin::Pin, result::Result};

/// Request metadata extracted outwith the request body.
pub struct RequestParts {
    /// Protocol-specific packet or message identifier used for routing.
    pub id: u32,
    /// Correlation identifier, if present.
    pub correlation_id: Option<u64>,
    /// Protocol-defined metadata bytes (for example headers) required to
    /// interpret the body.
    pub metadata: Vec<u8>,
}

/// Streaming request body.
pub type RequestBodyStream =
    Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static>>;
```

- Handlers MAY receive `RequestParts` plus `RequestBodyStream` rather than a
  fully reassembled `Vec<u8>`.
- Wireframe MAY expose an `AsyncRead` adaptor for `RequestBodyStream` so
  protocol crates can reuse existing parsers.
- The default remains “buffered request” to preserve Wireframe’s existing
  transparent assembly ergonomics for small messages and simple protocols.

This decision is symmetrical with `Response::Stream`, but applies the same
capability-maturity constraints as existing features: opt-in, explicit, and
safe by default.[^philosophy]

### 2) A generic multi-frame message assembler abstraction

Wireframe will provide a generic message assembly hook (conceptually a
`MessageAssembler`) so protocol crates can supply protocol-specific parsing and
continuity rules, while Wireframe supplies the shared buffering machinery and
limit enforcement.

#### Composition with transport-level fragmentation and reassembly

`MessageAssembler` is not a replacement for transport-level fragmentation and
reassembly. The features operate at different layers:

- Transport fragmentation/reassembly reconstructs a *single* logical packet
  whose payload was split across transport fragments, and is intended to be
  transparent to routing and handlers.[^fragmentation]
- `MessageAssembler` reconstructs (or streams) a *protocol message* whose body
  is split across *multiple protocol packets* (for example, an initial header
  packet plus N continuation packets).

When both are enabled, Wireframe applies them in the following order:

1. Decode one packet from the transport framing (for example a
   length-delimited codec).
2. Apply transport reassembly if the packet is a fragment; yield a complete
   packet payload once the fragment series is complete.
3. Apply `MessageAssembler` to complete packets to produce either:
   - one buffered request body, or
   - a streaming request body that the handler consumes incrementally.
4. Route and invoke handlers.

This ordering ensures protocol crates migrating to `MessageAssembler` do not
need to special-case transport fragments: the assembler only sees complete
packet payloads and focuses on protocol continuity rules.

For screen readers: the following sequence diagram shows the decode → fragment
reassembly → message assembly → handler pipeline.

```mermaid
sequenceDiagram
  autonumber
  participant Transport as Transport framing
  participant Frag as Fragment reassembly
  participant Asm as MessageAssembler
  participant Handler as Router/Handlers

  Transport->>Frag: decode packet bytes
  alt transport fragment series incomplete
    Frag-->>Transport: buffer and await more fragments
  else transport fragment series complete
    Frag->>Asm: complete packet payload
    Asm-->>Handler: RequestParts + buffered/streaming body
  end
```

#### Implementation decisions (2026-02-12)

- The inbound integration seam for this ADR is `src/app/inbound_handler/mod.rs`
  and `src/app/frame_handling/`, not `src/connection/`, because inbound decode
  and dispatch already occur in the app-layer connection loop.
- Message-assembly parsing, length, and continuity violations are treated as
  inbound deserialization failures and therefore use the same threshold-based
  invalid-data policy as other malformed inbound input.
- Idle timeout ticks purge expired entries from both transport fragmentation
  and message-assembly state, so stale partial assemblies do not linger across
  long-lived connections.

At a minimum, the hook must allow a protocol to provide:

- a per-frame header parser (including “first frame” versus “continuation
  frame” handling);
- a message key for multiplexing interleaved assemblies;
- declared or inferred expected total size (when available);
- per-fragment length expectations; and
- continuity validation (ordering, missing fragments, duplicate fragments).

Wireframe will provide, centrally:

- a stable hook trait and header model for protocol crates. The initial public
  surface is:

```rust
use wireframe::message_assembler::{
    ContinuationFrameHeader,
    FrameHeader,
    FrameSequence,
    FirstFrameHeader,
    MessageAssembler,
    MessageKey,
    ParsedFrameHeader,
};

pub trait MessageAssembler: Send + Sync + 'static {
    fn parse_frame_header(
        &self,
        payload: &[u8],
    ) -> Result<ParsedFrameHeader, std::io::Error>;
}

pub struct ParsedFrameHeader {
    header: FrameHeader,
    header_len: usize,
}

pub enum FrameHeader {
    First(FirstFrameHeader),
    Continuation(ContinuationFrameHeader),
}

pub struct FirstFrameHeader {
    pub message_key: MessageKey,
    pub metadata_len: usize,
    pub body_len: usize,
    pub total_body_len: Option<usize>,
    pub is_last: bool,
}

pub struct ContinuationFrameHeader {
    pub message_key: MessageKey,
    pub sequence: Option<FrameSequence>,
    pub body_len: usize,
    pub is_last: bool,
}
```

- buffering and assembly state management;
- enforcement of maximum total message size, maximum fragment size, timeouts,
  and “max in-flight bytes”; and
- a clear failure mode (back-pressure where safe, early abort where required).

This generalizes the intent of the existing fragmentation adaptor design
without introducing protocol-specific assumptions.[^fragmentation]

#### Failure modes and cleanup semantics

Wireframe will make budget failures explicit and deterministic so protocol
implementers can rely on the behaviour across crates:

- **Soft budget pressure (back-pressure):** when inbound buffering approaches
  the per-connection in-flight cap, Wireframe MUST pace further reads by
  applying short per-iteration pauses before polling the next packet. For
  streaming bodies backed by bounded queues, this naturally suspends the reader
  when the queue is full.
- **Hard cap exceeded during assembly (pre-handler):** if accepting a fragment
  or continuation packet would exceed the configured per-message or per-
  connection cap, Wireframe MUST:
  - abort that in-flight assembly immediately;
  - drop and free the partial buffers for the affected message key; and
  - surface `std::io::ErrorKind::InvalidData` from the inbound processing
    path, applying the same decode-failure policy as other invalid inbound
    frames.

  No handler is invoked for the aborted message. Wireframe does not attempt to
  synthesize a protocol error response at this stage; clients observe a closed
  connection unless the protocol itself provides an earlier, explicit error
  path.
- **Hard cap exceeded during handler body streaming:** `RequestBodyStream` MUST
  yield a `std::io::Error` (with `std::io::ErrorKind::InvalidData`) and then
  terminate.

  Wireframe MUST record the request as failed for observability and MUST
  release any remaining buffered bytes for the message key. Wireframe MUST
  continue processing subsequent requests on the connection unless the protocol
  crate chooses to close the connection as part of its error handling.

  If the handler ignores the error, it does so with incomplete data:
  `RequestBodyStream` has terminated, so the handler cannot recover the
  remaining bytes. The handler MAY still translate the error into a protocol
  response.

These rules ensure partial assemblies never linger after a limit is exceeded,
and that “bytes buffered” accounting returns to a consistent state promptly.

### 3) Configurable per-connection memory budgets and back-pressure

Wireframe will standardize memory budgeting for inbound assembly and buffering
at the connection layer, so protocols do not need to implement their own
resource accounting to remain safe.

#### Configuration surface and precedence

Budgets will be configured on the connection’s `WireframeApp` instance. Because
`WireframeServer` constructs a fresh `WireframeApp` from the factory closure
per accepted connection, these settings are naturally per-connection.

- Wireframe will add a `WireframeApp` builder method (for example
  `memory_budgets(...)`) to explicitly set budgets.
- Wireframe MAY also expose optional global budget caps on `WireframeServer` so
  operators can bound total buffered bytes across all connections.
- If budgets are not set explicitly, defaults MUST be derived from
  `buffer_capacity` in the same way fragmentation defaults are derived today
  (for example, scaling a maximum message size from the per-connection frame
  budget).[^hardening]
- If both transport fragmentation and `MessageAssembler` are enabled, the
  effective message cap is whichever guard triggers first. Operators SHOULD set
  the fragmentation `max_message_size` and the message assembly per-message cap
  to compatible values to avoid surprising early termination.

Precedence is:

1. Per-connection budgets set on the `WireframeApp` instance.
2. Optional global budget caps (if enabled).
3. Derived defaults based on `buffer_capacity` (and, where appropriate, the
   configured fragmentation settings).

#### Implementation decisions (2026-02-17)

- Wireframe now exposes `wireframe::app::MemoryBudgets`, a dedicated
  configuration value containing three non-zero byte caps: `bytes_per_message`,
  `bytes_per_connection`, and `bytes_in_flight`.
- `WireframeApp` now exposes `memory_budgets(...)` to attach that
  configuration per app instance (and therefore per accepted connection).
- Roadmap item `8.3.1` is configuration-surface only; runtime enforcement,
  back-pressure behaviour, and derived defaults remain in follow-on items
  `8.3.2` through `8.3.5`.

#### Implementation decisions (2026-02-21)

- Roadmap item `8.3.2` implements hard-cap budget enforcement in
  `MessageAssemblyState`. Budget tracking is embedded directly in the assembly
  state rather than a separate wrapper, since the state already owns all
  assembly lifecycle.
- A new `with_budgets()` constructor accepts optional `connection_budget`
  and `in_flight_budget` limits. The integration layer (`assembly.rs`) threads
  `MemoryBudgets` from `WireframeApp` and computes the effective per-message
  limit as `min(max_message_size, bytes_per_message)`.
- Budget checks are applied after single-frame early return (single-frame
  messages are never buffered and skip aggregate checks).
- On budget violation the offending partial assembly is freed, and the error
  is surfaced as `ConnectionBudgetExceeded` or `InFlightBudgetExceeded`, both
  routed through the existing `DeserFailureTracker` as `InvalidData`.
- Budget enforcement helpers are extracted to `src/message_assembler/budget.rs`
  to keep `state.rs` under the 400-line file limit.
- At this point, back-pressure (`8.3.3`) and derived defaults (`8.3.5`)
  remained future work.

#### Implementation decisions (2026-02-23)

- Roadmap item `8.3.3` now implements soft-limit back-pressure in the inbound
  read loop (`src/app/inbound_handler/mod.rs`) by pausing briefly before
  polling the next frame when buffered assembly bytes are under pressure.
- Soft pressure is computed from assembly-state buffered bytes versus the
  smaller aggregate cap (`min(bytes_per_connection, bytes_in_flight)`), with a
  threshold of 80% to engage pacing before hard-cap rejection.
- The soft-limit policy is implemented in
  `src/app/frame_handling/backpressure.rs` to keep `inbound_handler.rs` and
  `state.rs` within the repository file-size constraint.
- Under sustained pressure, pacing is applied as short per-iteration pauses
  rather than an indefinite read stop, so in-flight assemblies can continue to
  make progress.

#### Implementation decisions (2026-02-26)

- Roadmap item `8.3.4` implements hard-cap connection abort as a
  defence-in-depth safety net in the inbound read loop. When total buffered
  bytes strictly exceed the aggregate cap
  (`min(bytes_per_connection, bytes_in_flight)`), the connection is terminated
  immediately with `InvalidData`, bypassing the `DeserFailureTracker` counter.
- The hard-cap check is combined with the soft-limit check into a single
  `evaluate_memory_pressure()` function in
  `src/app/frame_handling/backpressure.rs`, returning a `MemoryPressureAction`
  enum (`Continue`, `Pause`, or `Abort`). This keeps the inbound loop
  (`src/app/inbound_handler/mod.rs`) within the 400-line file limit.
- The hard cap uses `>` (strictly exceeds) for the comparison, matching the
  `check_aggregate_budgets` convention in `budget.rs`. The limit value itself
  is permitted.
- Under normal operation, per-frame budget enforcement (`8.3.2`) prevents
  total buffered bytes from exceeding the limit. The hard cap catches the edge
  case where this invariant is violated.

#### Implementation decisions (2026-02-27)

- Roadmap item `8.3.5` implements derived default memory budgets. When
  `WireframeApp::memory_budgets(...)` is not called, sensible defaults are
  derived at connection time from `codec.max_frame_length()` (the frame budget
  set via `buffer_capacity()`).
- Multipliers applied to `frame_budget`:
  - `bytes_per_message = frame_budget × 16` (aligned with fragmentation's
    `DEFAULT_MESSAGE_SIZE_MULTIPLIER`).
  - `bytes_per_connection = frame_budget × 64` (allows four concurrent
    message assemblies at maximum message size).
  - `bytes_in_flight = frame_budget × 64` (same as per-connection; the
    aggregate cap is a single value).
- Derivation is lazy — budgets are computed at runtime in `process_stream()`
  via `resolve_effective_budgets()`, not stored on the builder. Changing
  `buffer_capacity` or swapping codecs adjusts derived defaults automatically.
- `default_memory_budgets()` lives in `src/app/builder_defaults.rs` alongside
  `default_fragmentation()`, following the same multiplier-from-frame-budget
  pattern. `resolve_effective_budgets()` lives in
  `src/app/frame_handling/backpressure.rs`, co-located with budget evaluation.
- Explicit budgets always take precedence over derived defaults (ADR-002
  precedence rule: explicit > global caps > derived defaults).

#### Implementation decisions (2026-03-01)

- Roadmap item `8.3.6` adds comprehensive test coverage for the three-tier
  per-connection memory budget protection model (items `8.3.1` through `8.3.5`).
- Three `#[tokio::test]` unit tests validate the `apply_memory_pressure()`
  async function for each `MemoryPressureAction` variant (`Abort` returns
  `InvalidData`, `Pause` invokes the purge closure, `Continue` is a no-op).
- A `budget_cleanup` BDD suite (3 scenarios) validates end-to-end cleanup
  semantics: timeout purge reclaims budget headroom for subsequent frames,
  completed assemblies reclaim budget for subsequent frames, and connection
  close frees all partial assemblies via RAII drop of `MessageAssemblyState`.
- A `budget_transitions` BDD suite (3 scenarios) validates pressure
  transitions: soft-limit pacing escalates to connection termination after
  repeated per-frame rejections, assembly completion recovers the connection
  from soft-limit pressure, and the tightest aggregate dimension
  (`min(bytes_per_connection, bytes_in_flight)`) controls enforcement when the
  two dimensions differ.
- Cleanup relies entirely on Rust's RAII semantics. When `process_stream`
  returns, its local `message_assembly: Option<MessageAssemblyState>` drops,
  which drops the internal `HashMap<MessageKey, PartialAssembly>`, freeing all
  partial body and metadata buffers. No custom `Drop` implementation is needed.

#### Implementation decisions (2026-11-22)

- The per-message cap now measures the bytes a message retains rather than its
  body alone. `max_message_size` (and the `bytes_per_message` budget it is
  narrowed by) counts the first frame's metadata plus the accumulated body, so
  a message cannot reach the cap with a body and then exceed it by carrying
  metadata as well. Metadata is retained state until dispatch, so excluding it
  understated what the cap bounded.
- Both admission paths use the same checked helper, `check_size_limit`, rather
  than one measuring metadata and the other not.
- The declared-total contract in ADR 015 is unchanged: `total_body_len` counts
  body bytes only. A declaration larger than the first frame's body is counted
  in place of the actual body when the cap is measured, so a declaration can
  only tighten the size limit, never relax it.
- Both assembly styles apply that cap. The streaming route was added after this
  change was written, and it inherits the same rule: the streaming first-frame
  admission measures metadata plus the larger of the body and the declared
  total through `check_size_limit`, so an unrepresentable sum is rejected
  rather than saturating to a value a `usize::MAX` limit would accept.
- See [ADR 015](adr-0015-declared-total-body-length-is-authoritative.md) for the
  declaration's own enforcement points and the stage order between them.

#### Budget enforcement

- Budgets MUST cover: bytes buffered per message, bytes buffered per
  connection, and bytes buffered across in-flight assemblies.
- When budgets are approached, Wireframe SHOULD apply back-pressure by pausing
  further reads / assembly work rather than eagerly buffering more data.
- When a hard cap is exceeded, Wireframe MUST abort early and release partial
  state.

This aligns with the existing hardening guidance and extends it beyond
fragmentation to cover streaming request bodies and other assembly
paths.[^hardening]

### 4) A “write from reader/stream” transport helper

Wireframe will provide a transport-level helper (conceptually
`send_streaming(frame_header, body_reader)`) that:

- reads from an `AsyncRead` or byte stream;
- emits frames using a configured chunk size (with protocol-provided headers);
- handles flushing and timeouts consistently; and
- integrates with the existing connection actor, instrumentation, and hooks.

This reduces duplicate “read N bytes, stamp header, write frame” loops across
protocol implementations while keeping header semantics protocol-defined.

#### Implementation decisions — send streaming (2026-02-26)

- Roadmap items `8.4.1`–`8.4.5` are implemented in
  `src/client/send_streaming.rs`, which lives alongside the inbound
  `streaming.rs` to form a symmetric inbound/outbound pair.
- `SendStreamingConfig` is a configuration struct with optional `chunk_size`
  and `timeout` fields, following the project convention of grouping related
  parameters in meaningfully named structs. When `chunk_size` is not set, it is
  auto-derived as `max_frame_length - frame_header.len()`.
- `SendStreamingOutcome` reports `frames_sent: u64` on successful completion.
  On failure, the error is returned directly without an outcome; callers must
  assume the operation may have been partially successful.
- The timeout wraps the entire `send_streaming` operation (not per-frame).
  This matches the `preamble_exchange.rs` pattern and prevents unbounded total
  duration. Per-frame timeouts can be layered on later if needed.
- Timeout errors surface as
  `ClientError::Wireframe(WireframeError::Io(TimedOut))`, consistent with how
  other I/O errors propagate through the client.
- The error hook is invoked on all failure paths (transport errors and
  timeouts), consistent with `send`, `send_envelope`, and `call_streaming`.
- `send_streaming` operates on raw bytes (`frame_header: &[u8]`,
  `body_reader: R: AsyncRead + Unpin`) rather than typed envelopes, keeping
  header semantics protocol-defined as specified in this ADR.

Timeouts MUST fail the current send operation and MUST not emit a partial frame.

If a timeout occurs, `send_streaming` MUST return
`std::io::ErrorKind::TimedOut` to the caller and MUST stop emitting further
frames for that operation. The connection actor SHOULD treat this as a
transport-level write failure and terminate the connection, because the peer
may have observed a truncated frame on the wire.

Retries MUST be treated as non-idempotent unless the protocol header semantics
make duplication safe.

`send_streaming` MUST not perform automatic retries. Callers MUST assume the
operation may have been partially successful: any frames sent before the error
remain sent.

### 5) Testkit utilities for fragmentation and streaming

Wireframe will publish official test utilities that can:

- feed partial frames / fragments into an in-process app;
- simulate slow readers and writers to exercise back-pressure; and
- assert emitted frames and reassembly outcomes deterministically.

These utilities should build on the existing `wireframe_testing` companion
crate, and may be re-exported as `wireframe::testkit` behind a dedicated
feature to keep the core crate lightweight.[^testing]

Implementation note for roadmap item `8.5.2`: `wireframe_testing` now exposes
`SlowIoPacing` and `SlowIoConfig`, together with slow-I/O driver helpers for
raw frames, default length-delimited payloads, and codec-aware payload/frame
round trips. The pacing model is additive and duplex-based: tests can slow the
client write direction, the client read direction, or both, while keeping the
rest of the in-process app harness unchanged.

Implementation note for roadmap item `8.5.3`: `wireframe_testing::reassembly`
now provides snapshot-based assertion helpers for both `Reassembler` and
`MessageAssemblyState`. The helpers use typed expectation enums and return
`TestResult<()>` instead of panicking, which keeps them reusable from `rstest`
integration tests and `rstest-bdd` step definitions.

Implementation note for roadmap item `8.5.4`: the phase-8.5 helper families now
live in `wireframe::testkit` behind the dedicated `testkit` feature, with
`wireframe_testing` acting as a compatibility facade for those same APIs. This
keeps the main crate opt-in, avoids a Cargo dependency cycle, and gives
downstream protocol crates a first-party import path.

## Consequences

- Wireframe gains an explicit “streaming request body” surface alongside the
  existing streaming response surface, with clear opt-in semantics.
- The fragmentation / reassembly implementation is factored so its buffering
  and limit enforcement can be reused for other multi-frame assembly patterns.
- Connection configuration must grow to represent per-connection memory
  budgets, and the connection actor must consistently apply those budgets for
  inbound buffering and assembly.
- Transport code gains a reusable “write from reader/stream” helper, reducing
  duplicated protocol implementations and making timeout and chunking behaviour
  consistent.
- The test helper story becomes first-class, enabling downstream protocol crates
  to write behavioural tests for fragmentation and streaming without
  re-building bespoke harnesses.

## Addendum (2026-11-09)

The handler-facing streaming shapes in §1 were never wired into dispatch.
[ADR 017](adr-0017-remove-route-extractors-and-app-data.md) removes
`StreamingBody` and the extractor module: route handlers receive only `&E`, and
the server creates no body channel. `RequestParts`, `RequestBodyStream`, and
`RequestBodyReader` remain as caller-owned primitives, and `body_channel` lets
a producer and consumer pair them explicitly. The decision to provide those
primitives stands; the claim that handlers opt into them does not.

## Addendum (2026-11-15)

The handler-facing streaming shapes in §1 are now wired into dispatch.
[ADR 018](adr-0018-streaming-request-body-dispatch.md) adds an opt-in
`WireframeApp::streaming_route` that delivers `RequestParts` and a
`RequestBodyStream` to its handler as frames arrive, so this section's claim
holds again for routes that register that way. Buffered routes are unchanged,
`StreamingBody` and the extractor module stay removed, and ADR 018 records the
dispatch slot, budget accounting, and body lifecycle that supersede this ADR's
implementation notes where they overlap.

## Addendum (2026-12-07)

The client now participates in both layers described above. This addendum
extends §3 and §4 to the initiating role; it does not change the server's wire
format or limits.

- `WireframeClientBuilder::enable_fragmentation` (or
  `fragmentation(Some(cfg))`) installs transport fragmentation on the client.
  Outbound requests are split with the server's `FRAG` encoding, and inbound
  replies are reassembled under the same `FragmentationConfig` bounds.
- `WireframeClientBuilder::with_message_assembler` installs a protocol
  `MessageAssembler` for inbound replies. It runs after transport reassembly
  and before the caller's type is deserialized.
- Both layers operate on server-compatible `Envelope` values. A client whose
  serializer cannot encode and decode that form cannot use them.
- Partial state is connection-local, swept on a deadline, and reported as
  `ClientError::AssemblyTimeout` when abandoned. A fragmented request that
  fails after its first frame is reported as `ClientError::PartialWrite` and
  must not be retried on the same connection.
- `send_streaming_with_header` accepts a per-chunk header generator, so a
  protocol can encode a length, sequence number, or final-fragment flag. The
  static `send_streaming` header form is retained.

[^streaming]:
    See `docs/multi-packet-and-streaming-responses-design.md` and
    [ADR 0001](adr-0001-multi-packet-streaming-response-api.md).

[^fragmentation]:
    See `docs/generic-message-fragmentation-and-re-assembly-design.md`.

[^philosophy]:
    See `docs/the-road-to-wireframe-1-0-feature-set-philosophy-and-capability-maturity.md`.

[^hardening]:
    See `docs/hardening-wireframe-a-guide-to-production-resilience.md`.

[^testing]:
    See `docs/wireframe-testing-crate.md`.

## Amendments

### Native protocols

Superseded in part for native protocols by proposed
[ADR 0033](adr-0033-native-wire-contract.md) on acceptance.

Keep bounded assembly and streaming. The existing client helpers require an
envelope. Native assembly takes its keys and completion rules from the protocol
and may operate without those helpers.
