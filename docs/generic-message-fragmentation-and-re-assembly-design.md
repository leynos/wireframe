# Comprehensive design: Generic message fragmentation & re‑assembly

## 1. Introduction and philosophy

Many robust network protocols, from modern Remote Procedure Call (RPC) systems
to legacy financial standards, require the ability to split a single logical
message into multiple physical frames. This can be necessary to respect Maximum
Transmission Unit (MTU) limits, handle large data payloads, or align with
encryption block sizes. `wireframe`'s current model, which processes one
inbound frame to one logical frame, cannot handle this.

This document details the design for a generic, protocol-agnostic fragmentation
and reassembly layer. The core philosophy is to treat this as a **transparent
middleware**. Application-level code, such as handlers, should remain unaware
of the underlying fragmentation, dealing only with complete, logical messages.
This new layer will be responsible for automatically splitting oversized
outbound frames and meticulously reassembling inbound fragments into a single,
coherent message before they reach the router.

> Status: design proposal. API names, trait bounds, and configuration shapes
> may change before stabilization.

This feature is a critical component of the "Road to Wireframe 1.0," designed
to seamlessly integrate with and underpin the streaming and server-push
capabilities.

## 2. Design goals and requirements

The implementation must satisfy the following core requirements:

<!-- markdownlint-disable MD013 MD060 -->
| ID  | Goal                                                                                                                                                                                                                   |
| --- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| G1  | Transparent inbound reassembly → The router and handlers must always receive one complete, logical Frame.                                                                                                              |
| G2  | Transparent outbound fragmentation when a payload exceeds a configurable, protocol-specific size.                                                                                                                      |
| G3  | Pluggable Strategy: The logic for parsing and building fragment headers, detecting the final fragment, and managing sequence numbers must be supplied by the protocol implementation, not hard-coded in the framework. |
| G4  | Denial‑of‑service (DoS) protection: The reassembly process must be hardened against resource exhaustion attacks via strict memory and time limits.                                                                     |
| G5  | Zero Friction: Protocols that do not use fragmentation must incur no performance or complexity overhead. This feature must be strictly opt-in.                                                                         |
<!-- markdownlint-enable MD013 MD060 -->

## 3. Core architecture: the `FragmentAdapter`

The feature is exposed as a public `FragmentAdapter` trait plus a default
implementation (`DefaultFragmentAdapter`) that wraps `Fragmenter` and
`Reassembler`. Protocol-specific stacks can still layer additional strategy
codecs around this adapter.

```plaintext
Socket I/O ↔ [Compression] ↔ FragmentAdapter ↔ Router/Handlers
```

This layered approach ensures that fragmentation is handled on clear-text,
uncompressed data, as required by most protocol specifications.

### 3.1 State management for multiplexing

A critical requirement for modern protocols is the ability to handle
interleaved fragments from different logical messages on the same connection.
To support this, the `FragmentAdapter` will not maintain a single reassembly
state, but a map of concurrent reassembly processes.

Per-connection memory budgets are now standardized across all assembly paths.
While `max_message_size` remains as a per-message cap, it works alongside
per-connection limits covering bytes buffered per message, bytes buffered per
connection, and bytes buffered across in-flight assemblies. See
[Section 9](#9-composition-with-streaming-requests-and-messageassembler). The
complete budget configuration and enforcement model is in [ADR 0002][adr-0002].

```rust
pub trait FragmentAdapter: Send + Sync {
    fn fragment<E: Fragmentable>(&self, packet: E) -> Result<Vec<E>, FragmentationError>;
    fn reassemble<E: Fragmentable>(
        &mut self,
        packet: E,
    ) -> Result<Option<E>, FragmentAdapterError>;
    fn purge_expired(&mut self) -> Vec<MessageId>;
}

pub struct DefaultFragmentAdapter {
    fragmenter: Fragmenter,
    reassembler: Reassembler,
}
```

`DefaultFragmentAdapter` delegates message-ID sequencing to `Fragmenter` and
in-flight reassembly state management (including timeout expiry) to
`Reassembler`.

### 3.2 Canonical fragment header (November 2025 update)

The opt-in phase 7 helper uses three fields. Protocols with different fragment
semantics would use the native assembly proposed in [RFC 0007][native-parts].
That path is not available today: the RFC is proposed, the current assembly
hook requires first/continuation classification (see
[Section 9.2](#92-processing-pipeline)), and
[ADR 0033](adrs/adr-0033-native-wire-contract.md) leaves the native path
pending acceptance. It would need no synthetic fragment header or
final-fragment flag.

[native-parts]: rfcs/rfc-0007-budgets-scheduling-and-assembly.md

The helper's fields are:

- `message_id: MessageId` – a unique identifier for the logical message.
- `fragment_index: FragmentIndex` – a zero-based counter tracking fragment
  ordering.
- `is_last_fragment: bool` – signals that the logical message is complete.

These primitives live in `wireframe::fragment` alongside helper types such as
`FragmentSeries`, which validates ordering and completion for a single message.
The series keeps only lightweight state (message identifier, expected next
index, completion flag) so codecs can embed it without heap allocations.

```rust
use wireframe::fragment::{FragmentHeader, FragmentIndex, FragmentSeries, MessageId};

let mut series = FragmentSeries::new(MessageId::new(7));
let header = FragmentHeader::new(MessageId::new(7), FragmentIndex::zero(), false);
assert!(series.accept(header).is_ok());
```

These fields describe the helper's internal bookkeeping. The proposed native
path can instead signal completion through a declared total length.

### 3.3 Fragmenter helper (17 November 2025 update)

To simplify outbound slicing before the full adapter arrives, the crate now
ships a small `Fragmenter` helper. It accepts a `NonZeroUsize` payload cap and
creates sequential fragments tagged with `MessageId`, `FragmentIndex`, and the
`is_last_fragment` flag described above. The helper exposes three entry points:

- `fragment_message` serializes any type implementing the `Message` trait and
  splits the resulting bytes into fragments.
- `fragment_bytes` chunks an owned `Vec<u8>` and allocates a fresh `MessageId`.
- `fragment_with_id` lets callers supply the identifier explicitly when a
  higher transport layer already tracks the logical message identifier.

Each call yields a `FragmentBatch`, a lightweight container that exposes the
shared `MessageId`, reports whether the message was fragmented, and can be
iterated to drain individual `FragmentFrame` structs. Those frames surface the
`FragmentHeader` alongside their payload bytes, making it trivial to wrap them
in a protocol-specific envelope or log detailed fragment metadata during tests.
The helper detects `FragmentIndex` overflow and returns an explicit error so
protocols can downgrade to streaming or reject the payload before building an
invalid sequence.

### 3.4 Wire encoding (November 2025 implementation)

Phase 7 adopts a concrete on-wire layout for fragments that mirrors
`fragment::payload::{encode_fragment_payload, decode_fragment_payload}`. Each
fragment payload is prefixed with the ASCII marker `FRAG`, a big-endian `u16`
header length (derived from `fragment_overhead()`), the bincode-encoded
`FragmentHeader` using `config::standard()`, and finally the fragment bytes.
The header must fit within `u16::MAX`; changing the header structure or bincode
configuration requires updating this section alongside the code. The
length-delimited codec therefore observes one frame per fragment; the encoded
body is bounded by `fragment_payload_cap + fragment_overhead`.

`WireframeApp` keeps fragmentation disabled by default and now requires
explicit configuration via `enable_fragmentation()` or
`fragmentation(Some(cfg))`. When enabled, defaults derive
`fragment_payload_cap` from `buffer_capacity`, cap reassembled messages at 16×
that budget, and use a 30-second expiry window.

## 4. Public API: `FragmentAdapter` and `FragmentStrategy`

The `FragmentAdapter` contract defines lifecycle ownership for fragmentation
and reassembly, including purge control. `WireframeApp` drives purge scheduling
on read-timeout ticks, while external callers can drive eviction manually
through `FragmentAdapter::purge_expired`.

The `FragmentStrategy` trait remains the protocol-specific extension point for
parsing and encoding strategy headers when protocols need custom wire layouts.

### 4.1 Trait Definition

The trait is designed to be context-aware and expressive, allowing it to model
a wide range of protocols.

```rust
use bytes::BytesMut;
use std::io;

/// Metadata decoded from a single fragment's header.
#
pub struct FragmentMeta {
    /// The size of the payload in this specific fragment.
    pub payload_len: usize,
    /// The total size of the fully reassembled message, if known.
    /// This allows for efficient pre-allocation of the reassembly buffer.
    pub total_message_len: Option<usize>,
    /// True if this is the final fragment of a logical message.
    pub is_final: bool,
    /// An identifier for the logical message this fragment belongs to.
    /// This is essential for multiplexing.
    pub msg_id: Option<u64>,
    /// The sequence number of this fragment within its logical message.
    pub seq: Option<u64>,
}

/// A trait that defines the fragmentation rules for a specific protocol.
pub trait FragmentStrategy: 'static + Send + Sync {
    /// The logical frame type this strategy operates on.
    type Frame: FrameLike;

    /// Determines the maximum payload size for fragments of a given logical frame.
    /// This allows for dynamic fragment sizes based on message type or content.
    fn max_fragment_payload(&self, frame: &Self::Frame) -> usize;

    /// Decodes a fragment header from the provided buffer.
    ///
    /// On success, returns `Ok(Some((meta, header_len)))` where `header_len` is the
    /// number of bytes consumed from the buffer for the header.
    ///
    /// Returns `Ok(None)` if the buffer does not yet contain a full header.
    /// Returns `Err` for a malformed header.
    fn decode_header(&self, src: &mut BytesMut) -> io::Result<Option<(FragmentMeta, usize)>>;

    /// Emits a header for an outbound fragment into the destination buffer.
    fn encode_header(
        &self,
        dst: &mut BytesMut,
        // The full logical frame being fragmented, for context.
        frame: &Self::Frame,
        // Metadata for the current fragment being encoded.
        payload_len: usize,
        is_final: bool,
        msg_id: u64,
        seq: u64,
    ) -> io::Result<()>;
}
```

The delivered implementation uses `FragmentHeader` with a mandatory `MessageId`
and `FragmentIndex`; the `FragmentMeta` shape above is a protocol-strategy
sketch. `Reassembler` retains no total-length hint and grows its payload buffer
as fragments arrive rather than pre-allocating from one.

### 4.2 Configuration

Developers will enable fragmentation by adding the `FragmentAdapter` to their
codec chain via the `WireframeApp` builder.

```rust
// Pseudo‑API: enable fragmentation with a strategy on the codec stack.
WireframeServer::new(|| {
    let mut app = WireframeApp::new();
    app
        .codec(app.length_codec())
        .codec(FragmentAdapter::new(MySqlStrategy::new()))
        .route(/* ... */)
})
```

Configure the same max frame length for all codec instances on inbound and
outbound paths.

```rust,no_run
use async_stream::try_stream;
use wireframe::{app::WireframeApp, Response};

async fn fragmented() -> Response<Vec<u8>> {
    // `FragmentAdapter` splits oversized payloads automatically.
    Response::Vec(vec![vec![0_u8; 128 * 1024]])
}

async fn streamed() -> Response<Vec<u8>> {
    Response::Stream(Box::pin(try_stream! {
        yield vec![1, 2, 3];
    }))
}
```

`async-stream` is the canonical crate for constructing dynamic
`Response::Stream` values.

## 5. Implementation Logic

### 5.1 Inbound path (re‑assembly)

The reassembly logic is the most complex part of the feature and must be robust
against errors and attacks.

1. **Header Decoding:** The adapter reads from the socket buffer and calls
   `strategy.decode_header()`. If it returns `Ok(None)`, it waits for more data.

2. **Payload Extraction:** Once a header is decoded, the adapter ensures the
   full payload for that fragment is available in the buffer before proceeding.

3. **Multiplexed State Management:** Each built-in fragment carries a
   `MessageId` in its `FragmentHeader`; `Reassembler` has no non-multiplexed
   single-series mode. The adapter looks the identity up in its `buffers` map.

   - **New Message:** When the identity is unknown:

     - A first fragment must carry `FragmentIndex::zero()`; any other index is
       an ordering error.

     - If the fragment is final, it is a single-fragment message. It is
       returned immediately without being buffered or charged against the
       aggregate caps.

     - Otherwise, the per-message and aggregate admission checks run before a
       `PartialMessage` is created. The partial stores the ordering tracker
       (`FragmentSeries`), the concatenated payload buffer, and the
       `started_at` timestamp used for expiry. The payload is copied from the
       fragment on arrival; no total-length hint is retained and the buffer is
       not pre-allocated from one.

   - **Continuing Message:**

     - Duplicate fragment indices are suppressed without appending bytes,
       while indices ahead of the expected position are ordering errors and
       drop the partial.

     - The buffer's potential new size is checked against `max_message_size`
       and the aggregate caps before the payload is appended. A failure drops
       the partial and releases its accounting.

   - **Final Fragment:** If the fragment is final, the full payload is
     extracted from the `PartialMessage`, the entry is removed from the map,
     and the complete logical frame continues down the codec chain.

4. **Timeout handling:** Each buffered partial also contributes one
   `(started_at, message id)` record to a `BTreeSet` ordered by start time.
   Insertion and removal helpers keep the map, the byte accounting, and the
   index in step, so the index always holds exactly one record per live partial
   and a completed or rejected series cannot leave a stale record behind.
   `push_at` sweeps expiry before it examines the incoming fragment, and
   `purge_expired_at` walks only the expired prefix: it compares the earliest
   start time against the timeout and stops at the first record still inside
   it. A sweep therefore costs `O((k + 1) log n)` for `k` expired entries
   instead of `O(n)` over every live partial, and each expired series is
   inspected once. The comparison is inclusive
   (`now.saturating_duration_since(started_at) >= timeout`), so a partial
   expires exactly on its deadline, and a backwards clock reading only keeps
   partials alive while the timeout is non-zero. Purge ownership remains
   explicit: callers invoke `FragmentAdapter::purge_expired()` according to
   their scheduling policy. `WireframeApp` invokes this on read-timeout ticks;
   protocol harnesses and tests can invoke it directly to drive deterministic
   eviction. The order in which expired identifiers are reported is unspecified.

### 5.2 Outbound path (fragmentation)

The outbound path is simpler and purely procedural.

1. **Size Check:** When `write(frame)` is called, the adapter checks
   `frame.len()` against `strategy.max_fragment_payload(&frame)`.

2. **No Fragmentation:** If the frame is small enough, it is passed directly to
   the next codec in the chain.

3. **Fragmentation:** If the frame is too large:

   - A new `msg_id` is generated via
     `next_outbound_msg_id.fetch_add(1, Ordering::Relaxed)`.

   - The adapter iterates through the frame's payload in chunks of
     `max_fragment_payload`.

   - For each chunk, it calls `strategy.encode_header()` to write the fragment
     header (with the correct `msg_id`, `seq`, and `is_final` flag) into a
     buffer, propagating any error, followed by the payload chunk.

   - Each fully formed fragment is then passed individually to the next
     codec.

### 5.3 Shared packet storage (December 2026)

The two internal outbound packet paths — the server's `fragment_packet` used by
`DefaultFragmentAdapter` and the client's `send_fragmented` used by
`ClientAssembly` — fragment one immutable `bytes::Bytes` payload instead of
copying every chunk into a new vector. The decision is recorded in
[ADR 033](adrs/adr-0033-shared-packet-payload-storage-for-outbound-fragmentation.md).

A crate-private `SharedPacket` owns a packet's route identifier, optional
correlation identifier, and payload `Bytes`. Consuming `FragmentParts` into the
owner adopts the vector through `Bytes::from` without copying. The checked
cursor walk lives once in `src/fragment/plan.rs`; both the public
`Fragmenter::fragment_bytes` path and the crate-private
`Fragmenter::fragment_shared` path validate every range and index through it.
The public path still copies each validated range into an owned `FragmentFrame`
because its borrowed input may not outlive the batch. The shared path returns
`SharedFragmentBatch::Singleton` without making any views when the payload fits
one fragment, and otherwise returns `SharedFragment` views made with
`Bytes::slice` after bounds validation. `Fragmenter::with_fresh_id` keeps one
identifier allocation per call, including empty and singleton input.

The server path encodes each borrowed view into the contiguous wire payload at
`encode_fragment_payload` and rebuilds packets with the owner's route and
correlation; a singleton recovers the sole payload vector at `FragmentParts`
reconstruction. The client decodes into the same owner, keeps the original
serialized frame bytes for singleton sends, and carries the packet's route and
correlation separately from the request hook correlation. Views are batch-local
and never stored on connection state.

Residual copies remain deliberate: `encode_fragment_payload` still builds each
contiguous wire vector, the public `Fragmenter` path still yields owned frames,
serializer output remains `Vec<u8>` until roadmap item `11.1.2`, and the client
outbound path keeps a decode copy in `ClientAssembly::decode_outbound` because
`parse_envelope` allocates a fresh `Envelope` payload vector rather than
borrowing the serialized frame. Shared views span the fragment batch after that
decode; the outbound path is not end-to-end copy-free.

## 6. Synergy with other 1.0 features

This feature is designed as a foundational layer that other features build upon.

- **Streaming Responses:** Handlers will use `Response::Stream` to yield
  *logical* frames. If a yielded frame is larger than the configured limit, the
  `FragmentAdapter` will automatically and transparently split it into multiple
  physical fragments before it reaches the socket.

- **Asynchronous Pushes:** Similarly, a call to `push_handle.push(large_frame)`
  sends a single logical frame. The `FragmentAdapter` ensures it is correctly
  fragmented before transmission. The application code remains blissfully
  unaware of the underlying network constraints.

## 7. Measurable objectives and success criteria

<!-- markdownlint-disable-next-line MD013 -->
| Category        | Objective                                                                                                                                  | Success Metric                                                                                                                                                                             |
| --------------- | ------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| API Correctness | The FragmentStrategy trait and FragmentAdapter are implemented exactly as specified in this document.                                      | 100% of the public API surface is present and correctly typed.                                                                                                                             |
| Functionality   | A large logical frame is correctly split into N fragments, and a sequence of N fragments is correctly reassembled into the original frame. | An end-to-end test confirms byte-for-byte identity of a payload at the configured max_message_size after being fragmented and reassembled.                                                 |
| Multiplexing    | The adapter can correctly reassemble two messages whose fragments are interleaved.                                                         | A test sending fragments A1, B1, A2, B2, A3, B3 must result in two correctly reassembled messages, A and B.                                                                                |
| Resilience      | The adapter protects against memory exhaustion from oversized messages.                                                                    | A test sending fragments that exceed max_message_size must terminate the connection and not allocate beyond the configured cap (including allocator overhead).                             |
| Resilience      | The adapter protects against resource leaks from abandoned partial messages.                                                               | A test that sends an initial fragment but never the final one must result in the partial buffer being purged after the reassembly_timeout duration has passed.                             |
| Performance     | The overhead for messages that do not require fragmentation is minimal.                                                                    | A criterion benchmark passing a stream of small, non-fragmented frames through the FragmentAdapter must show < 5% throughput degradation compared to a build without the adapter.          |
| Resilience      | The adapter enforces the configured `max_message_size`, `fragment_payload_cap`, and `reassembly_timeout` used in production.               | Benchmarks and regression tests assert the 16× message cap, per-fragment payload cap derived from buffer capacity, and a 30s timeout for purging stale assemblies (WireframeApp defaults). |

## 8. Design decisions (14 November 2025, updated 17 November 2025)

- Adopted `FragmentHeader`, `MessageId`, and `FragmentIndex` as the canonical,
  serializer-agnostic metadata describing every fragment emitted or consumed by
  the transport layer. These types now live in `wireframe::fragment` so any
  protocol component can construct, inspect, or log fragment details without
  talking to codec internals.
- Added `FragmentSeries` to enforce ordering invariants per logical message,
  surfacing precise diagnostics (`MessageMismatch`, `IndexMismatch`,
  `SeriesComplete`, `IndexOverflow { last }`). The `IndexOverflow` variant
  carries a `last: FragmentIndex` field recording the final valid index before
  the counter would overflow `u32::MAX`. This helper keeps the reassembly logic
  deterministic and enables behavioural tests to assert transport-level
  guarantees without standing up a full codec pipeline.
- Introduced `Fragmenter`, `FragmentBatch`, and `FragmentFrame` as reusable
  outbound helpers. They generate monotonic `MessageId` values, split large
  payloads into capped fragments, and return typed collections that are simple
  to wrap in protocol-specific envelopes or feed into behavioural tests before
  the full `FragmentAdapter` lands.
- Added a transport-agnostic `Reassembler` that mirrors the outbound helper on
  the inbound path. It buffers fragments per `MessageId` via `FragmentSeries`,
  drops the partial buffer when ordering breaks, enforces a configurable
  `max_message_size`, and exposes caller-driven timeout purging. This prevents
  abandoned assemblies from exhausting memory.
- Added an explicit duplicate-handling policy for active series: duplicate
  fragment indices are suppressed and do not append payload bytes, while
  out-of-order indices still fail reassembly and clear partial state.
- Changed app-level fragmentation configuration to explicit opt-in. Builders no
  longer auto-enable fragmentation; callers must use `enable_fragmentation()` or
  `fragmentation(Some(cfg))`.
- Assigned purge scheduling ownership to the adapter caller via
  `FragmentAdapter::purge_expired()`. `WireframeApp` drives this on timeout
  ticks, and external callers can schedule purges directly.

## 9. Composition with streaming requests and MessageAssembler

Transport-level fragmentation and reassembly is one layer in a broader
processing pipeline. [ADR 0002][adr-0002] introduces a protocol-level
`MessageAssembler` abstraction that operates above the transport layer.
Understanding how these layers compose is essential for protocol implementers.

### 9.1 Layer distinction

The two layers serve different purposes:

- **Transport fragmentation/reassembly** (`FragmentAdapter`): Reconstructs a
  *single* logical packet whose payload was split across transport fragments.
  This layer is transparent to routing and handlers; they never observe
  individual fragments.

- **Protocol-level message assembly** (`MessageAssembler`): Reconstructs (or
  streams) a *protocol message* whose body is split across *multiple protocol
  packets*—for example, an initial header packet plus N continuation packets.
  This layer is protocol-specific and integrates with the handler dispatch path.

### 9.2 Processing pipeline

When both layers are enabled, Wireframe applies them in the following order:

1. Decode one packet from the transport framing (for example, a length-delimited
   codec).
2. Apply transport reassembly if the packet is a fragment; yield a complete
   packet payload once the fragment series is complete.
3. Apply `MessageAssembler` to complete packets to produce one buffered
   request body.
4. Route and invoke handlers.

Streaming request bodies are delivered by the connection runtime when a route
opts in with `WireframeApp::streaming_route`, rather than being an assembler
output; see [ADR 018](adrs/adr-0018-streaming-request-body-dispatch.md) and
[ADR 017](adrs/adr-0017-remove-route-extractors-and-app-data.md).

In operational terms, each layer owns a distinct hand-off:

- the transport codec and optional `FragmentAdapter` are responsible only for
  delivering one complete protocol packet;
- `MessageAssembler::parse_frame_header` classifies that packet as either the
  first frame or a continuation frame for one logical message;
- Wireframe strips the parsed protocol header, tracks assembly state by
  message key, and accumulates the assembled body for dispatch; and
- buffered handlers observe only the buffered, protocol-facing payload, while a
  streaming route observes `RequestParts` and each delivered chunk; no
  `StreamingBody` extractor exists.

The shared, payload-only hook cannot classify markerless fragments from a
connection's assembly state or infer completion from accumulated body length.
The interface change is deferred; see
[ADR 0025](adrs/adr-0025-defer-stateful-message-assembler-classification.md)
and the proposed
[RFC 0007 markerless assembly fixture](rfcs/rfc-0007-budgets-scheduling-and-assembly.md#markerless-assembly-fixture).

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
    Asm-->>Handler: assembled buffered body
  end
```

This ordering ensures protocol crates migrating to `MessageAssembler` do not
need to special-case transport fragments: the assembler only sees complete
packet payloads and focuses on protocol continuity rules.

Wireframe exposes the hook surface as
`wireframe::message_assembler::MessageAssembler`, and applications register an
implementation via `WireframeApp::with_message_assembler`. The hook is stored
on the app instance and is applied in the inbound runtime pipeline in
`WireframeApp` connection handling, after transport reassembly and before
handler dispatch.

For protocol authors, the boundary rule is simple:

- use fragmentation when one protocol packet exceeds the transport frame
  budget;
- use `MessageAssembler` when one logical request spans multiple protocol
  packets; and
- enable both when a large logical request may itself contain transport
  fragments.

Fragmentation is transport plumbing. `MessageAssembler` is protocol continuity.

### 9.3 Client-side application

`WireframeClient` applies the same two layers in both directions, opt-in via
`WireframeClientBuilder::enable_fragmentation` (or `fragmentation(Some(cfg))`)
and `WireframeClientBuilder::with_message_assembler`.

- **Outbound.** The serialized message is decoded into a server-compatible
  `Envelope`. If its payload exceeds the fragment cap, the client splits it
  with the same `Fragmenter` the server uses, re-encodes each fragment
  envelope, and writes the frames in order. A message that fits in one frame is
  written unchanged, byte for byte. Once a frame has been written, a later
  preparation failure is reported as `ClientError::PartialWrite`: the request
  may have been partially received, so it is neither retried nor reused.
- **Inbound.** Each frame is decoded into an `Envelope`. A `FRAG` payload is
  reassembled first; the resulting protocol payload is then passed through the
  installed `MessageAssembler`, using the server's admission, ordering, size,
  and timeout rules. Only the completed logical message is deserialized as the
  caller's type. Unfragmented, unassembled frames keep their original bytes.

The layers are connection-local. Partial state is owned by the client, bounded
by the same `FragmentationConfig` fields as the server, and swept before each
frame and at a deadline. An abandoned partial is reported as
`ClientError::AssemblyTimeout` rather than silently discarded. An installed
assembler sees every inbound frame, including a streaming response's terminator.

The client's `ResponseStream` uses the same logical receive path as `receive`,
so a fragmented or multi-frame stream element is yielded as one complete
message. Both paths stop absorbing after a bounded number of physical frames
per poll and wake themselves, keeping a busy peer from monopolizing a task.

Both existing client helpers use `Envelope` and require a serializer that can
encode and decode the server-compatible envelope form. The default
`BincodeSerializer` does. Changing the serializer on a builder clears the
layers; reinstall them afterwards.

### 9.4 Memory budget integration

Per-connection memory budgets apply across both layers. Budgets cover:

- bytes buffered per message;
- bytes buffered per connection; and
- bytes buffered across in-flight assemblies.

These limits are configured through `WireframeApp::memory_budgets(...)`. When
that builder is not called explicitly, Wireframe derives defaults from the
current `buffer_capacity`, so the same protection model still applies.

The fragment adapter also enforces `max_message_size`, `reassembly_timeout`,
`max_concurrent_partials`, and `max_buffered_bytes`. The latter two optional
limits bound the number of incomplete messages and their combined payload bytes.
`max_buffered_bytes` counts retained payload bytes only: per-partial metadata,
spare `Vec` capacity, and any minimum per-entry charge are excluded.
`max_concurrent_partials` therefore remains the guard that bounds empty or tiny
incomplete series that a byte cap would admit cheaply. An aggregate fragment
cap breach aborts the connection immediately; per-message failures follow the
counted deserialization failure policy. See [ADR 0002][adr-0002] for the
connection memory-budget model.

#### Retained-byte adapter

Both accounting paths reserve and release their payload bytes through a
crate-private `retained_bytes` adapter over
[`bytebudget`](https://docs.rs/bytebudget/latest/bytebudget/). The dependency is
`bytebudget` `0.0.1-rc.1`: a pre-release with no features and no dependencies,
`no_std`, Apache-2.0 licensed, and a declared `rust-version` of 1.88.
Wireframe's own MSRV is 1.95, so the crate builds on every toolchain the
project supports. The Apache-2.0 dependency is compatible with Wireframe's ISC
licence; it is recorded here because the dependency is mandatory rather than
optional.

The adapter owns one `ByteBudget` and is the only place that converts between
the callers' `usize` domain and the primitive's fixed `u64` accounting domain.
It provides four roles:

- a checked conversion from `usize` to `ByteCount`;
- a representable domain limit, so an uncapped ledger still rejects a total
  that cannot be expressed in `usize`;
- a non-mutating `check` and a failure-atomic `try_reserve`; and
- a failure-atomic `release` that reports an over-release instead of
  wrapping.

Limits, error categories, expiry, and the decision about which bytes to charge
are Wireframe policy and remain outside the adapter. Fragment reassembly maps
its optional `max_buffered_bytes` directly onto the primitive limit. Message
assembly keeps an uncapped, domain-limited payload ledger and applies its
connection and in-flight limits as policy over the charged total.

Charges are logical payload lengths: bytes written into the retained `Vec`s,
not their capacity, allocator overhead, or the lifetime of a shared backing
buffer. Fragment reassembly charges each partial's payload length. Message
assembly charges the first frame's metadata plus body and each continuation
body, and separately charges a fixed `MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES`
(64) per live entry against the aggregate budgets; the entry charge is policy
over a derived total and is not stored in the payload ledger. Streaming
assemblies retain ordering state only and are excluded from the payload ledger.
This preserves the existing payload-byte definition.

Both paths use checked arithmetic. A total that `usize` cannot represent is
rejected rather than saturated: the reported `attempted` value is `usize::MAX`,
and an uncapped path reports `NonZeroUsize::MAX` as the limit. A configured cap
is reported unchanged. A failed reservation or insertion leaves the ledger as
it was. Each recorded charge is released once, on completion, expiry,
rejection, or cancellation; tearing down an owner drops its ledger with it, and
there is no custom `Drop` release path. Mutation is not unwind-atomic: if an
allocation aborts the process, no unwinding release is expected.

This migration does not implement RFC 0007's capacity charging,
shared-allocation ownership, charge transfer, or retained-after-close
guarantees. In particular, the ledger does not account for backing allocation
capacity or for bytes that outlive the assembly that charged them.

An optional shared limit supplements this logical payload ledger.
`MessageAssemblyState::with_budget_limits` accepts a boxed `AssemblyBudget`.
The layout adapter implements this port with `LayoutBudget` and supplies an
`AssemblyCharge` for each message. A buffered partial acquires one item and its
storage charge before insertion. Continuations reuse charged spare capacity.
When the body outgrows its buffer, the assembler requests geometric growth
within the message limit. If the shared budget cannot admit that headroom, the
assembler tries the exact required length at most once per partial. A second
refusal of growth headroom discards the partial with
`SharedMemoryBudgetExceeded`, even if an exact replacement would fit. This
keeps total copying linear in body length. Ordinary growth at least doubles
capacity until the final capped allocation, and the single fallback copies at
most one body. Both buffers remain charged until the old one drops. Discarding
a partial releases its charge. Completion transfers the charge to shared
payload storage until the last owner releases it. Single-frame messages acquire
the same charge before copying. A child scope holds an item in each ancestor
for as long as any guard keeps it alive. Streaming, fragmentation and the
default transport configuration remain unchanged.

Fragment and message-assembly buffered bytes are summed for pressure decisions,
including when message assembly is disabled. Message assembly applies two
further rules from [ADR 0021][adr-0021]:

- Each buffered partial is charged a fixed
  `MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES` (64 bytes) in aggregate admission and
  pressure checks, through `total_charged_bytes()`, so an empty buffered
  assembly is not free.
- Streaming partials carry no entry charge but count towards the
  concurrent-assembly cap. The server path defaults that cap to
  `DEFAULT_MAX_CONCURRENT_ASSEMBLIES` (64) unless
  `WireframeApp::max_concurrent_assemblies` overrides it; directly constructed
  `MessageAssemblyState` values remain uncapped.

The assembled-message size cap and the assembly expiry are configured
independently of transport fragmentation, per [ADR 0026][adr-0026].
`WireframeApp::message_assembly` takes a `MessageAssemblyConfig`; an explicit
value wins, then the fragmentation configuration's `max_message_size` or
`reassembly_timeout` when fragmentation is enabled, then the frame-derived
default (sixteen frames, thirty seconds). Derived memory budgets grow to admit
an explicit cap, while explicit budgets apply as written. The expiry is always
finite, and every eviction increments
`wireframe_message_assemblies_expired_total`. The connection's read wait is
bounded by the earliest live assembly deadline, and the loop sweeps whenever it
regains control, so a stalled partial is evicted at its configured expiry even
when `read_timeout_ms` is longer. A reply-producing action — a buffered handler
still running, or a reply being written — owns the assembly state until it
settles, so it defers the sweep until then. A reply write cannot be interrupted
without abandoning a partially written frame; it is bounded by shutdown and,
once the peer is unobservable, by the peer-close grace.

Budget enforcement is shared across the full inbound assembly pipeline:

1. **Per-frame enforcement** rejects any newly arrived frame that would exceed
   the configured message or aggregate caps.
2. **Soft-pressure pacing** pauses inbound reads once buffered bytes reach 80%
   of the smaller aggregate budget (`bytes_per_connection` and
   `bytes_in_flight`).
3. **Hard-cap abort** terminates the connection if total buffered bytes
   strictly exceed that aggregate cap.

The soft-limit implementation paces reads by inserting a short pause before
polling the next inbound frame once buffered bytes reach 80% of the smaller
aggregate budget (`bytes_per_connection` and `bytes_in_flight`). This keeps
pressure visible without permanently stalling assemblies that still need
additional frames to complete. If total buffered bytes strictly exceed the
aggregate cap (100%), the connection is terminated immediately with
`InvalidData` as a defence-in-depth safety net.

If both transport fragmentation and `MessageAssembler` are enabled, the
effective message cap is whichever guard triggers first:

- fragmentation's `max_message_size` for one reassembled transport packet; or
- message assembly's `bytes_per_message` budget for one logical request.

Operators should set those limits to compatible values. Otherwise a request may
be valid at the protocol layer but still terminate early at the transport
boundary, or vice versa.

Single-frame requests that complete immediately do not count against aggregate
buffer budgets because they do not remain buffered in assembly state.

See [ADR 0002][adr-0002] for the complete budget configuration surface and
failure mode semantics.

[adr-0002]: adrs/adr-0002-streaming-requests-and-shared-message-assembly.md
[adr-0021]: adrs/adr-0021-bound-concurrent-message-assemblies.md
[adr-0026]: adrs/adr-0026-configure-message-assembly-independently-of-fragmentation.md
