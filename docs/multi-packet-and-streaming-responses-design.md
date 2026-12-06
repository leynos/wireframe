# Comprehensive Design: Multi-Packet & Streaming Responses

## 1. Introduction & Philosophy

The initial version of `wireframe` established a robust, strictly
request-response communication model. This design was intentionally simple but
is insufficient for the rich, conversational protocols that define modern
networking, such as database wire formats (MySQL, PostgreSQL), message brokers
(MQTT), and RPC systems (gRPC). These protocols frequently require a single
request to elicit a multi-part or open-ended sequence of response frames.

This document details the design for a first-class, protocol-agnostic streaming
response feature. The core philosophy is to enable this complex functionality
through a simple, declarative, and ergonomic API. By embracing modern
asynchronous Rust patterns, the design avoids the complexities of imperative,
sink-based APIs and provides a unified handler model that is both powerful for
streaming and simple for single-frame replies.

This feature is a key component of the "Road to Wireframe 1.0," working in
concert with asynchronous push messaging and fragmentation to create a fully
duplex and capable framework.

## Contents

- [1. Introduction & Philosophy](#1-introduction--philosophy)
- [2. Design Goals & Requirements](#2-design-goals--requirements)
- [3. Core Architecture: Declarative Streaming][sec-3]
  - [3.1 The Connection Actor's Role][sec-31]
  - [3.2 The `async-stream` Crate][sec-32]
  - [3.3 End-of-stream Signalling][sec-33]
- [4. Public API Surface][sec-4]
  - [4.1 The `Response` Enum][sec-41]
  - [4.2 Tuple-Based Multi-Packet Responses][sec-42]
  - [4.3 The `WireframeError` Enum][sec-43]
- [5. Handler Implementation Patterns][sec-5]
  - [5.1 Single-Frame Reply (Unchanged)][sec-51]
  - [5.2 Small, Multi-Part Result (`Response::Vec`)][sec-52]
  - [5.3 Large or Dynamic Stream (`Response::Stream`)][sec-53]
- [6. Stream Lifecycle and Error Handling][sec-6]
  - [6.1 Stream Termination][sec-61]
  - [6.2 Error Propagation][sec-62]
  - [6.3 Cancellation Safety & `Drop` Semantics][sec-63]
- [7. Synergy with Other 1.0 Features][sec-7]
- [8. Measurable Objectives & Success Criteria][sec-8]
- [9. Alternatives considered](#9-alternatives-considered)
- [10. Design decisions](#10-design-decisions)
- [11. Streaming request bodies](#11-streaming-request-bodies)
- [12. Client-side streaming consumption](#12-client-side-streaming-consumption)

[sec-3]: #3-core-architecture-declarative-streaming

[sec-31]: #31-the-connection-actors-role

[sec-32]: #32-the-async-stream-crate

[sec-33]: #33-end-of-stream-signalling

[sec-4]: #4-public-api-surface

[sec-41]: #41-the-response-enum

[sec-42]: #42-tuple-based-multi-packet-responses

[sec-43]: #43-the-wireframeerror-enum

[sec-5]: #5-handler-implementation-patterns

[sec-51]: #51-single-frame-reply-unchanged

[sec-52]: #52-small-multi-part-result-responsevec

[sec-53]: #53-large-or-dynamic-stream-responsestream

[sec-6]: #6-stream-lifecycle-and-error-handling

[sec-61]: #61-stream-termination

[sec-62]: #62-error-propagation

[sec-63]: #63-cancellation-safety--drop-semantics

[sec-7]: #7-synergy-with-other-10-features

[sec-8]: #8-measurable-objectives--success-criteria

## 2. Design Goals & Requirements

The implementation must satisfy the following core requirements:

<!-- markdownlint-disable MD060 -->
| ID  | Requirement                                                                                                          |
| --- | -------------------------------------------------------------------------------------------------------------------- |
| G1  | Allow a handler to send zero, one, or many frames for a single logical response.                                     |
| G2  | Provide transparent back-pressure: writers must suspend when outbound capacity is exhausted.                         |
| G3  | Integrate with protocol-specific sequencing rules (e.g., per-command counters) without hard-coding any one protocol. |
| G4  | Keep the simple “single-frame reply” path untouched; upgrading should be optional and ergonomic.                     |
| G5  | Work symmetrically for servers and clients built with wireframe.                                                     |
<!-- markdownlint-enable MD060 -->

## 3. Core Architecture: Declarative Streaming

The cornerstone of this design is a move to a purely **declarative streaming
model**. Handlers declaratively return a description of the entire response.
This approach significantly simplifies the API surface, improves testability,
and eliminates a class of resource management issues associated with sink-based
designs.

### 3.1 The Connection Actor's Role

The existing connection actor model is well-suited to consume these declarative
responses. When a handler returns a `Response::Stream`, the actor will take
ownership of the stream and poll it for new frames within its main `select!`
loop.

Back-pressure emerges naturally from this design. The `select!` loop awaits
writing each frame to the socket. If the socket is slow and its buffer fills,
the `write` operation will suspend the actor task. This suspension prevents the
actor from polling the response stream for the next frame, which in turn
propagates back-pressure all the way to the stream's producer without any
explicit channel management.

### 3.2 The `async-stream` Crate

To provide an ergonomic way for developers to generate streams using
imperative-style logic (e.g., inside a `for` loop), `wireframe` adopts and
recommends the `async-stream` crate. This crate provides macros (`stream!` and
`try_stream!`) that transform imperative `yield` statements into a fully
compliant `Stream` object. This gives developers the intuitive feel of
imperative code generation with minimal API complexity. The library recommends
this pattern as the canonical way to build `Response::Stream` values.

### 3.3 End-of-stream Signalling

`ConnectionActor` classifies how a multi-packet channel finished using a
`MultiPacketTerminationReason` helper. When `recv` returns `None`, the actor
records a `Drained` completion and logs an `info!` event that includes the
connection identifier, peer address, and correlation identifier. A caller that
registers `stream_end_frame` on the actor's hooks receives the terminator as a
queued frame, and `on_command_end` runs only after that frame has been written.

On a prepared server connection the actor carries no terminator hook. The
inbound handler calls [`WireframeProtocol::stream_end_frame`] after the
response has been driven to completion and writes the returned frame directly
through the connection's frame pipeline. `before_send` and outbound metrics
observe it, and the adapter neither decodes nor restamps it, so tag, length, or
padding metadata that a custom codec keeps outside the payload survives and the
terminator carries the identifier the protocol encoded. The frame is not
byte-preserved, because `before_send` may still rewrite it. `on_command_end`
then runs after that final write. A shutdown or a clean peer half-close does
not by itself suppress either hook: the prepared response keeps running under
the idle grace, and if it completes, the terminator is written and
`on_command_end` runs. Cancellation suppresses the completion hook in both
cases, but the two are not the same. An idle grace that expires before the
response completes abandons the response itself, so `stream_end_frame` is never
asked for a terminator and neither the terminator nor `on_command_end` is
emitted. An abandoned terminator write is reached only after the response
completed and `stream_end_frame` supplied the frame: the write is abandoned
mid-flight, so the terminator never reaches the peer and `on_command_end` is
still suppressed, because a half-written terminator must not report completion.

The terminator write is bounded for the same reason the response frames are. A
peer that stopped reading can block the last frame as readily as any other, so
it is written under the same bound as every buffered frame: a write that is
ready proceeds, one that stalls is abandoned when the connection shuts down,
and one pending after the peer can no longer be observed is abandoned only once
the idle grace passes without the sink accepting it. An abandoned terminator
reports `Cancelled`, which also suppresses `on_command_end`. The connection is
closing, so a half-written response must not report completion.

A multi-packet frame whose originating request supplied no correlation
identifier keeps the identifier its producer set, matching the inheritance rule
used for single, vector, and streamed responses.

If the channel disconnects unexpectedly the termination reason becomes
`Disconnected`. The actor emits a `warn!` level log so operators can spot
broken senders, and the response still completes through the same
write-then-`on_command_end` path so higher layers release per-request resources.

[`WireframeProtocol::stream_end_frame`]: ../src/hooks.rs

Shutdown-driven closure is tracked separately through the `Shutdown` variant.
The actor logs the closure so observability tools can correlate it with control
plane events and clears any remaining state without synthesizing an
end-of-stream marker.

## 4. Public API Surface

The public API is designed for clarity, performance, and ergonomic flexibility.

### 4.1 The `Response` Enum

The `Response` enum is the primary return type for all handlers. It is enhanced
to provide optimized paths for common response patterns.

```rust
use futures_core::stream::Stream;
use std::pin::Pin;

/// Represents the full response to a request.
pub enum Response<F, E> {
    /// A single frame reply. The most common case.
    Single(F),

    /// An optimized response for a small, known list of frames.
    /// Avoids the overhead of boxing and dynamic dispatch for simple multi-part replies.
    Vec(Vec<F>),

    /// A potentially unbounded stream of frames for complex or dynamically generated responses.
    Stream(FrameStream<F, E>),

    /// Frames produced via a channel for multi-packet replies.
    MultiPacket(tokio::sync::mpsc::Receiver<F>),

    /// A response that sends no frames, indicating the request was handled
    /// but produced no output (e.g., after a server push).
    Empty,
}

/// A type alias for a type-erased, dynamically dispatched stream of frames.
pub type FrameStream<F, E> =
    Pin<Box<dyn Stream<Item = Result<F, WireframeError<E>>> + Send + 'static>>;
```

MultiPacket uses a `tokio::sync::mpsc::Receiver` to deliver frames one-by-one,
relying on channel back-pressure to pace senders. This intentionally couples
wireframe to the Tokio runtime; runtime agnosticism is not currently a goal.

This design allows simple, single-frame handlers to remain unchanged
(`Ok(my_frame.into())`) while providing powerful and efficient options for more
complex cases.

To simplify consumption, `Response::into_stream` converts any `Response`
variant into a `FrameStream`. Downstream code can iterate over frames without
matching `MultiPacket` or wiring channels. Both `Response::Vec` with an empty
vector and `Response::Empty` yield an empty stream.

### 4.2 Tuple-Based Multi-Packet Responses

To make `Response::MultiPacket` ergonomic for developers, handlers can return a
tuple containing a Tokio `mpsc::Sender` and an initial `Response`. The
connection actor interprets this tuple as a request to stream follow-up frames
from the paired channel after any immediate frames have been dispatched. This
is the blessed pattern recorded in
[ADR 0001](adrs/adr-0001-multi-packet-streaming-response-api.md).

Two helpers are planned to codify the intended ergonomics (they are specified
here for implementation in the follow-up to ADR 0001):

- `Response::with_channel(capacity)` will construct a bounded channel, return
  the sender, and wrap the receiver inside a `Response::MultiPacket`. This is
  the minimal entry-point for streams that do not need to send frames
  immediately.
- `Response::with_channel_and_initial(capacity, initial)` will extend the
  previous helper by allowing callers to provide the initial `Response`
  explicitly. The helper records the initial variant (`Single`, `Vec`, or
  `Empty`) alongside the multi-packet receiver so the connection actor can
  first emit the up-front frames and then enter streaming mode.

#### 4.2.1 Implemented helper: `Response::with_channel`

`Response::with_channel` is now available. It forwards to Tokio's
`mpsc::channel`, returning the sender with a `Response::MultiPacket` that owns
the receiver. The helper intentionally mirrors Tokio's panic on zero capacity;
propagating this behaviour keeps the API predictable for developers already
familiar with Tokio channels. Unit tests assert that the helper enforces
bounded capacity and drains frames in order, while the multi-packet Cucumber
feature exercises the helper end-to-end through a background producer task. The
fixture demonstrates the intended tuple return pattern: spawn a producer,
stream frames through the sender, and rely on the connection actor to manage
delivery and shutdown semantics.

When a tuple is returned, the connection actor:

- sends any frames embedded in the initial `Response` before transitioning into
  streaming mode;
- attaches the stored receiver to its outbound loop so subsequent frames flow
  through the same middleware, instrumentation, and hook pipeline; and
- observes Tokio channel semantics for back-pressure and cancellation. A slow
  client causes the receiver to stop draining, which in turn suspends
  `Sender::send` calls, while dropping all senders closes the channel and
  triggers the usual end-of-stream marker emission.

The helpers keep single-frame handlers unchanged whilst giving developers a
declarative mechanism to orchestrate long-running responses. Background tasks
can hold clones of the sender and deliver frames as they become available
without re-implementing connection logic.

```rust
use futures::StreamExt;
use tokio::sync::mpsc;
use wireframe::Response;

async fn handle_long_query(
    req: QueryRequest,
) -> Result<(mpsc::Sender<MyFrame>, Response<MyFrame, MyError>), MyError> {
    let header = MyFrame::ack(req.correlation_id);

    // Planned helper from this design; until shipped, handlers can manually
    // build the tuple by calling `tokio::sync::mpsc::channel` and constructing
    // `Response::MultiPacket`.
    let (tx, response) = Response::with_channel_and_initial(
        16,
        Response::Single(header),
    );

    let query = req.clone();
    let mut producer = tx.clone();
    tokio::spawn(async move {
        if producer.send(MyFrame::starting_chunk()).await.is_err() {
            return;
        }

        let mut rows = stream_rows(query);
        while let Some(Ok(row)) = rows.next().await {
            let frame = MyFrame::from(row);
            if producer.send(frame).await.is_err() {
                break;
            }
        }
    });

    Ok((tx, response))
}
```

The example illustrates how the planned helper lifts the receiver management
out of the handler. The initial response variant can be changed to
`Response::Vec` for a small batch of up-front frames or `Response::Empty` when
no immediate message is required. In every case the connection actor preserves
ordering: the initial frames are sent synchronously, the streamed frames
follow, and the channel closure triggers the protocol-specific end-of-stream
marker.

### 4.3 The `WireframeError` Enum

To enable more robust error handling, a generic error enum will be introduced.
This allows the framework and protocol implementations to distinguish between
unrecoverable transport failures and logical, protocol-level errors.

```rust
/// A generic error type for wireframe operations.
pub enum WireframeError<E> {
    /// An error occurred in the underlying transport (e.g., socket closed).
    /// These are typically unrecoverable for the connection.
    Io(std::io::Error),

    /// A protocol-defined error occurred (e.g., invalid request).
    /// The framework can pass this to the protocol layer to be formatted
    /// into a proper error frame before closing the stream.
    Protocol(E),
}

// Implement `From<std::io::Error>` for ergonomics.
impl<E> From<std::io::Error> for WireframeError<E> {
    fn from(e: std::io::Error) -> Self {
        WireframeError::Io(e)
    }
}
```

## 5. Handler Implementation Patterns

The following examples illustrate how developers will use the new API.

### 5.1 Single-Frame Reply (Unchanged)

Existing code continues to work without modification, fulfilling goal **G4**.

```rust
async fn handle_ping(_req: Request) -> Result<Response<MyFrame, MyError>, MyError> {
    // `MyFrame` implements `Into<Response<...>>`
    Ok(build_pong_frame().into())
}
```

### 5.2 Small, Multi-Part Result (`Response::Vec`)

For simple, fixed-size multi-part responses, like a MySQL result set header,
`Response::Vec` is both ergonomic and performant.

```rust
async fn handle_select_headers(_req: Request) -> Result<Response<MySqlFrame, MyError>, MyError> {
    // Pre-build frames for: column-count, column-def, EOF
    let frames = vec![];
    Ok(Response::Vec(frames))
}
```

### 5.3 Large or Dynamic Stream (`Response::Stream`)

For large or dynamically generated result sets, like a PostgreSQL `COPY OUT`
command, `async-stream` provides an intuitive way to generate the stream.

```rust
use async_stream::try_stream;

async fn handle_copy_out(req: PgCopyRequest) -> Result<Response<PgFrame, PgError>, PgError> {
    let response_stream = try_stream! {
        // First, yield the row description frame.
        yield PgFrame::row_description(&req.columns);

        // Now, iterate over the data source and yield a frame for each row.
        // The `?` operator will correctly propagate errors into the stream.
        for row in database::fetch_rows_for_copy(&req.table)? {
            yield PgFrame::data_row(row)?;
        }

        // Finally, yield the completion message.
        yield PgFrame::command_complete("COPY");
    };

      Ok(Response::Stream(Box::pin(response_stream)))
}
```

`async-stream` is the preferred crate for constructing dynamic
`Response::Stream` values. See `examples/async_stream.rs` for a complete
demonstration.

## 6. Stream Lifecycle and Error Handling

### 6.1 Stream Termination

A response stream is considered complete when the underlying `Stream`
implementation returns `Poll::Ready(None)`. The connection actor will detect
this and call the `on_logical_response_end` hook on the `WireframeProtocol`
trait, allowing the protocol implementation to reset any per-command state.

### 6.2 Error Propagation

If the stream yields an `Err(WireframeError<E>)`, the connection actor will:

1. **If** `WireframeError::Io`**:** Immediately terminate the connection, as
   this indicates a transport-level failure.

2. **If** `WireframeError::Protocol(e)`**:** Report the typed error `e` to the
   `handle_error` callback on the `WireframeProtocol` trait, so the protocol
   layer can record why the stream ended. A directly driven actor passes the
   error to its own hooks. A prepared server connection's actor owns none, so
   it keeps the error for the frame pipeline to report, and the hook runs only
   when the error's type matches, as described below.

A protocol error is not a transport failure, so it does not make the actor
return an error: a directly driven `ConnectionActor` records it, stops polling
the failed stream, and keeps running. A prepared server connection goes
further. The failed stream has no terminator, so a client cannot tell where it
ended, and a later reply would be read as part of it. The connection therefore
runs `handle_error` and `on_command_end`, then stops serving requests and
closes. On that path `handle_error` runs only when the error has the installed
protocol's `ProtocolError` type, or the protocol declares `ErasedProtocolError`
and so accepts every type; any other error is logged and skips the hook. See
[ADR 023](adrs/adr-0023-erase-the-protocol-error-at-the-application-builder.md).

### 6.3 Cancellation Safety & `Drop` Semantics

The design is inherently cancellation-safe. The `select!` macro in the
connection actor will drop the `FrameStream` future if another branch completes
first. Because `StreamExt::next()` is cancellation-safe, no frames will be
lost; the stream will simply be dropped.

Losing observation of the peer is not itself such a branch. A clean half-close,
and a buffered next request, both cancel only the per-dispatch observation
token; the inbound loop then keeps awaiting the same response, because the peer
may still be reading it. The actor switches to its bounded drain instead: each
wait for the next frame and each write are bounded separately by the idle
grace, so frames still arrive while the response makes progress and the stream
is dropped only once a wait or a write exceeds the grace. A vanished peer is
therefore still released, but not before the interval that a valid half-close
needs.

A shutdown signal is likewise not such a branch on a prepared server
connection: that connection keeps driving a response its peer is still reading,
because ADR-014 requires it to drain across `stop()`. It enters the same
bounded drain, so shutdown bounds the response wait as well as the writes, and
a producer that yields nothing after the stop is cancelled at the grace rather
than pinning the connection. The direct actor API keeps the original
precedence, where a cancelled shutdown token ends the drive before another
frame is written.

Similarly, if a handler panics or returns early, the `Stream` object it created
is simply dropped. The connection actor will see the stream end as if it had
completed normally, ensuring no resources are leaked and the connection does
not hang.

## 7. Synergy with Other 1.0 Features

- **Asynchronous Pushes:** The connection actor's prioritized write loop (as
  defined in the outbound messaging design) will always poll for pushed
  messages *before* polling the response stream. This ensures that urgent,
  out-of-band messages are not starved by a long-running data stream.

- **Message Fragmentation:** Streaming occurs at the logical frame level. The
  `FragmentAdapter` will operate at a lower layer, transparently splitting any
  large frames yielded by the stream before they are written to the socket. The
  handler and streaming logic remain completely unaware of fragmentation.
  Outbound order is serializer → fragmentation → codec framing; inbound order
  is codec decode → fragment reassembly → deserialization.

- **Unified Codec Pipeline (server path):** On the server side, handler
  responses — including `Response::Stream` and `Response::MultiPacket` — pass
  through the `FramePipeline` (`src/app/codec_driver/mod.rs`) before reaching
  the wire. The pipeline applies fragmentation and outbound metrics uniformly
  to every `Envelope`, regardless of response variant. This ensures that large
  streaming frames are fragmented by the same path that fragments single-frame
  handler responses. The pipeline also owns the per-connection protocol hooks,
  so `before_send` runs on each codec-wrapped frame immediately before the
  transport write. Handler responses, including `Response::Stream` and
  `Response::MultiPacket`, are installed on the per-connection connection actor
  and written through a sink that borrows the same pipeline, so there is one
  serialization and hook ordering for every application response. The actor
  receives no fragmenter and no `before_send` hook of its own.

- **Streaming Request Bodies:** [ADR
  0002](adrs/adr-0002-streaming-requests-and-shared-message-assembly.md)
  introduces `RequestParts` and `RequestBodyStream` as the inbound counterpart
  to streaming responses, enabling incremental processing of large inbound
  payloads. The connection runtime delivers them to handlers registered with
  `WireframeApp::streaming_route`;
  [ADR 018](adrs/adr-0018-streaming-request-body-dispatch.md) records that
  decision. ADR 017 removed the extractor wrapper, not the primitives.

- **Unknown routes:** [ADR 024](adrs/adr-0024-unknown-route-fallback-handler.md)
  adds an optional application-wide fallback that answers buffered messages
  whose identifier has no registered route, while streaming routes keep their
  existing refusal and bypass the fallback.

- **MessageAssembler:** Protocol-level multi-frame message assembly integrates
  with streaming request bodies. The `MessageAssembler` abstraction allows
  protocol crates to supply protocol-specific parsing and continuity rules
  while Wireframe provides shared buffering machinery and limit enforcement.
  See the [fragmentation design][frag-design] for how transport-level
  fragmentation and protocol-level assembly compose. The hook is surfaced as
  `wireframe::message_assembler::MessageAssembler` and registered via
  `WireframeApp::with_message_assembler`.

[frag-design]: generic-message-fragmentation-and-re-assembly-design.md

## 8. Measurable Objectives & Success Criteria

<!-- markdownlint-disable MD013 -->

| Category        | Objective                                                                                                                                                                                                                                                                                                | Success Metric                                                                                                                                                                                              |
| --------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| API Correctness | The Response enum and FrameStream type alias are implemented exactly as specified in this document.                                                                                                                                                                                                      | 100% of the public API surface is present and correctly typed.                                                                                                                                              |
| Functionality   | A handler returning a stream of N frames results in N frames being written to the socket in the correct order.                                                                                                                                                                                           | A test suite confirms 100% frame delivery and strict ordering for Response::Vec and Response::Stream.                                                                                                       |
| Ergonomics      | The async-stream pattern is documented as the canonical approach for dynamic stream generation.                                                                                                                                                                                                          | The official examples and documentation exclusively use the declarative Response model.                                                                                                                     |
| Performance     | The Response::Vec variant has measurably lower allocation and dispatch overhead than Response::Stream for small, fixed-size responses.                                                                                                                                                                   | A criterion benchmark confirms that Response::Vec is at least 50% faster and performs fewer allocations than Response::Stream for a response of 10 frames.                                                  |
| Error Handling  | A WireframeError::Protocol error yielded from a stream triggers the handle_error protocol callback, when its type is the one the protocol declares or the protocol declares ErasedProtocolError, without failing a directly driven actor; a prepared server connection then closes without a terminator. | Tests confirm that the hook receives a matching typed error and is skipped for an undeclared one, that a directly driven actor keeps running, and that a prepared server connection stops serving requests. |

<!-- markdownlint-enable MD013 -->

## 9. Alternatives considered

Several options were evaluated before the tuple-based design was selected. Each
alternative fell short against one or more requirements in
[Section 2](#2-design-goals--requirements).

- **Exclusive use of `Response::Stream` with `async-stream`.** This approach
  keeps the API surface minimal but forces every producer to operate from a
  single async context. It struggles with goal **G1** (multiple producers) and
  erodes the ergonomics demanded by **G4** for simple upgrades, because
  handlers must manually interleave initial frames and ongoing data inside one
  stream.
- **Sink or callback-oriented APIs.** Providing a bespoke responder object would
  satisfy back-pressure but duplicates Tokio channel functionality, adds new
  abstractions contrary to the "adhere to existing architecture" constraint,
  and complicates lifecycle management. The tuple proposal retains the familiar
  Tokio channels and meets **G2** without bespoke sinks.
- **Blocking or partially streaming handlers.** Allowing handlers to emit
  frames sequentially without yielding undermines the framework's concurrency
  story and violates **G2** by removing natural back-pressure. It also risks
  head-of-line blocking for unrelated work, conflicting with the connection
  actor design described earlier.

Adopting the tuple with helpers therefore best satisfies the goals matrix while
staying true to the architecture already in production use.

## 10. Design decisions

- Multi-packet channels are driven inside the existing connection actor
  `select!` loop rather than by a detached task. This keeps a single locus for
  back-pressure, aligns with the production resilience guidance on avoiding
  orphaned tasks, and ensures orderly shutdown propagates to streaming work.
- Every prepared server connection installs handler responses on its own
  untracked connection actor, rather than writing them directly.
  `WireframeApp::route_response` stores the handler's `Response` in a deferred
  slot on `ServiceResponse`; the inbound loop installs it with the request
  correlation id and drives the actor through a sink that borrows the
  connection's `FramePipeline` and `Framed`. The actor therefore receives no
  fragmenter and no `before_send` hook: the pipeline applies both so that
  handler, stream, and multi-packet frames share one ordering. A streamed or
  multi-packet response is driven to completion before the next inbound frame
  is dispatched, so this change does not yet deliver independent input and
  output; [RFC 0004](rfcs/rfc-0004-duplex-session-driver.md) and roadmap item
  21.2.2 remain open. While such a response runs, the inbound loop still polls
  the read half for one frame, so a peer that leaves during an idle stream is
  noticed: a read error fails the connection, and a clean half-close lets the
  actor finish the response while bounding each idle wait to a 30-second idle
  grace. The same grace also bounds a write the peer never accepts, and server
  shutdown releases such a write immediately without preempting a response that
  is still making progress, so a readable peer's response still drains. That
  bound covers every write the prepared path performs, including `Single` and
  `Vec` responses and the protocol terminator: one frame is enough to block on
  a peer that stopped reading. A write that is ready still proceeds, so a
  cancellation observed mid-drain does not abandon frames the sink has already
  accepted. The grace bounds a wait rather than the response's whole lifetime:
  a response that keeps producing, and whose peer keeps accepting, renews the
  grace and is allowed to finish. Only a stall — no event within one grace, or
  a write the peer never accepts — ends the response. Once a request frame is
  buffered, the read half is no longer polled, so a later disconnect cannot be
  observed directly; the grace then bounds each wait of that response rather
  than proving the peer is gone. A shutdown request takes the same route.
  Instead of awaiting the next frame without a deadline, the actor switches to
  a bounded drain in which every wait and every write is bounded separately by
  the grace, so a producer that yields nothing after the stop is cancelled at
  the grace rather than pinning the connection. Either way the pending response
  cannot keep the connection task, its gauge guard, teardown, and the server
  drain pending indefinitely.
- The `ConnectionActor` owns the channel receiver and polls it via the
  main `select!` loop. Frames pass through `process_frame_common` so protocol
  hooks and metrics observe every packet. When the channel drains, the actor
  emits the protocol end-of-stream marker and invokes `on_command_end` to
  release per-request state.
- The actor captures the request's `correlation_id` before iterating the
  channel and stamps it onto every serialized frame. This preserves protocol
  invariants without requiring handlers to mutate frames post-creation and
  mirrors the message attribution strategy outlined in the capability roadmap.
- **Correlation provenance today.** The current implementation expects
  correlation to live inside the serialized `Envelope` payload. See the decode
  path in `src/app/inbound_handler/mod.rs` and the payload-carried correlation
  fields in `src/app/envelope.rs`.
- **Header correlation (if that is not the intent).** The boundary for
  injecting header correlation is the frame-to-`Envelope` step in
  `WireframeApp::decode_envelope` (`src/app/inbound_handler/mod.rs`). That is
  where the decoded frame and the deserialized `Envelope` are both available,
  so the runtime can merge header correlation into `Envelope::correlation_id`
  (for example, “if payload correlation is `None`, inherit from the header; if
  both exist and differ, log and pick a precedence rule”). On the outbound path,
  `FrameCodec::wrap_payload` receives the codec instance and raw `Bytes`, but
  it still cannot see correlation unless it is embedded in the payload.
  Supporting header correlation therefore requires a codec API that can wrap
  `Envelope` or `PacketParts` directly (for example, a `wrap_parts` or
  `wrap_envelope` helper alongside `wrap_payload`).
- Implementation stores the expected identifier alongside a closure built from
  the new `CorrelatableFrame` trait, ensuring frames can be stamped in a
  generic actor without constraining other protocols. Debug builds assert the
  stamped frame exposes the expected identifier so regressions fail fast.

Debug-mode assertions must guard this stamping by checking
`frame.correlation_id == request.correlation_id` before a frame is dispatched.
The actor enforces this invariant when accepting a new multi-packet channel:

```rust
// src/connection.rs
pub fn set_multi_packet(&mut self, channel: Option<mpsc::Receiver<F>>) {
    debug_assert!(
        self.response.is_none(),
        "ConnectionActor invariant violated: multi_packet requires no active response",
    );
    self.multi_packet = channel;
}
```

Document the assertion and add tests covering normal streaming, early receiver
closure, and error paths. This ensures reviewers can confirm the stamping
cannot regress or be removed.

- When the receiver reports closure, the actor emits the configured
  end-of-stream marker via the normal send path and then triggers the protocol
  lifecycle hooks. This guarantees downstream clean-up and observability cues
  stay consistent with other stream completions.
- Integration tests exercise the actor in a client-like configuration. They
  stream multiple envelopes, assert the terminator the actor queues inherits
  the request's `correlation_id`, verify a dropped producer logs a
  `reason=disconnected` warning, and ensure push-queue traffic interleaves with
  streamed frames without corrupting correlation identifiers.

## 11. Streaming request bodies

[ADR 0002](adrs/adr-0002-streaming-requests-and-shared-message-assembly.md)
extends Wireframe's streaming model to inbound requests, providing symmetry
with the outbound streaming capabilities documented above.

### 11.1 Handler-facing shapes

[ADR 017](adrs/adr-0017-remove-route-extractors-and-app-data.md) removed the
extractor wrapper, and
[ADR 018](adrs/adr-0018-streaming-request-body-dispatch.md) wires the
primitives into dispatch for opt-in streaming routes:

- `RequestParts` carries the routing and correlation metadata needed to
  dispatch the request before the body is fully received.
- `RequestBodyStream` yields body chunks incrementally, letting a consumer
  process large payloads without buffering the entire message in memory.

`RequestParts` exposes `id()`, `correlation_id()`, and `metadata()`.
`RequestBodyStream` is a pinned boxed stream of
`Result<Bytes, std::io::Error>`, and `RequestBodyReader` adapts that stream to
`AsyncRead` for parser reuse. A streaming route receives both values from the
connection runtime, which owns the byte-accounted channel behind the stream.
Code outside the runtime that owns both ends pairs them with `body_channel`.

The key design point is that routing metadata becomes available before the body
is complete. A consumer can inspect `RequestParts` immediately, then decide
whether to consume the body lazily, stream it into a parser, or stop early.

### 11.2 Opt-in semantics

The primitives are opt-in at route registration rather than in a handler
signature. `WireframeApp::route` keeps buffered dispatch, and
`WireframeApp::streaming_route` opts that route into incremental delivery. Code
outside the runtime that wants the pair constructs both ends itself:

```rust
use wireframe::request::{RequestBodyReader, body_channel};

let (tx, rx) = body_channel(16);
let mut reader = RequestBodyReader::new(rx);
```

Buffered or streaming dispatch is decided by which registration method names
the route, not by whether a caller constructs a channel pair.
`WireframeApp::route` keeps the buffered path, so the small-message path stays
ergonomic, and `WireframeApp::streaming_route` marks the routes where large
inbound bodies justify incremental delivery. The pair above exists for code
outside the runtime that produces and consumes a body of its own.

### 11.3 Symmetry with response streaming

Streaming request bodies mirror `Response::Stream`:

| Direction           | Type                | Back-pressure mechanism                               |
| ------------------- | ------------------- | ----------------------------------------------------- |
| Outbound (response) | `Response::Stream`  | Socket write suspension propagates to stream producer |
| Inbound (request)   | `RequestBodyStream` | Accounted channel capacity and connection budgets     |

Memory budgets cover inbound assembly, inbound streaming, and read pacing.
Outbound streaming is not limited by `bytes_per_message` or
`bytes_per_connection`; outbound frames remain subject to the codec's
`max_frame_length`. Inbound bytes are charged against those budgets on both
paths: a buffered assembly is charged for the body and metadata it retains, and
a streaming route is charged for each queued chunk. A consumer that stops
reading therefore pauses the inbound reads for that body, whether the body is
assembled first or streamed directly, rather than letting the queue grow.

The symmetry is conceptual, not identical in shape:

- outbound streaming emits protocol frames chosen by the handler; and
- inbound streaming emits request-body chunks from the connection runtime, or
  from whichever producer a caller has paired with `RequestBodyStream`.

That separation lets a consumer work from protocol metadata immediately without
exposing lower transport concerns.

### 11.4 Composition with MessageAssembler

When a protocol uses the `MessageAssembler` abstraction for multi-frame message
assembly, the assembler handles protocol-specific continuity rules (ordering,
missing frames, duplicate frames) while Wireframe provides shared buffering
machinery and limit enforcement. What it produces depends on the route: a
buffered route receives the completed request body, while a streaming route's
body is delivered to its handler chunk by chunk, so the assembler retains only
the partial's key, order state and declared total for it.

The inbound ordering is fixed:

1. transport framing decodes one packet;
2. optional transport fragmentation reassembles that packet if required;
3. `MessageAssembler` maps protocol packets into one logical request; and
4. route dispatch receives either the buffered body (buffered route) or each
   chunk as it is admitted (streaming route).

A streaming route has two delivery paths. The first streaming body on a
connection owns the single dispatch slot described in
[ADR 018](adrs/adr-0018-streaming-request-body-dispatch.md) and receives each
chunk as it is admitted. A streaming-route message that completes while another
streaming body holds the slot cannot be delivered incrementally: it is
assembled by the buffered path, parked in completion order, and later handed to
its handler as a single pre-filled chunk once the slot frees. Protocol authors
must therefore accept either incremental chunks or one complete body, and allow
for the buffering and the delivery delay that parking implies.

This means a protocol-specific assembler never needs to understand transport
fragments. It only sees complete protocol packets.

Per-connection memory budgets apply to the shared inbound assembly pipeline,
including buffered request assembly. Wireframe enforces:

- per-frame rejection when a new chunk would exceed the configured caps;
- soft-pressure read pacing at 80% of the smaller aggregate budget; and
- hard-cap abort with `InvalidData` if total buffered bytes strictly exceed the
  aggregate cap.

Chunks queued for a streaming handler are inside that accounting: they are
charged through the byte-accounted channel and added to the retained bytes
before pressure is evaluated. A caller-owned `RequestBodyStream` outside the
runtime is outside the accounting; there the caller chooses its channel
capacity.

See [ADR 0002](adrs/adr-0002-streaming-requests-and-shared-message-assembly.md)
for the complete specification,
[ADR 018](adrs/adr-0018-streaming-request-body-dispatch.md) for streaming
dispatch, and [ADR 017](adrs/adr-0017-remove-route-extractors-and-app-data.md)
for the removal of the extractor wrapper.

## 12. Client-side streaming consumption

Sections 3–6 document how the **server** produces streaming and multi-packet
responses. This section describes the symmetric **client** machinery that
consumes those responses, completing design goal **G5**.

### 12.1 Terminator detection via `Packet::is_stream_terminator`

The server emits a terminator frame via the `stream_end_frame` protocol hook.
The client must detect that frame to know when to stop reading. Rather than
introducing a new trait or a closure parameter, the `Packet` trait gains a
method with a backward-compatible default:

```rust
fn is_stream_terminator(&self) -> bool { false }
```

Protocol implementations override this to match their terminator format (for
example, `self.id == 0`). The approach was chosen over alternatives because:

- **Single abstraction.** `Packet` already models the protocol frame; adding
  terminator knowledge avoids a parallel hierarchy.
- **Backward-compatible.** The `false` default means existing `Packet`
  implementations compile without changes.
- **Symmetric.** Server produces terminators (`stream_end_frame`); client
  detects them (`is_stream_terminator`). The two hooks mirror each other.

### 12.2 `ResponseStream` type

`ResponseStream<'a, P, S, T, C>` implements `futures::Stream` and borrows the
`WireframeClient` exclusively for the duration of the stream. Each `poll_next`
call:

1. Reads the next length-delimited frame from the transport.
2. Deserializes it into `P` using the client's configured `Serializer`.
3. Checks `is_stream_terminator()`. A terminator whose identifier is absent or
   matches the request marks the stream as terminated and returns `None`. One
   stamped for a different request follows the mismatch path instead.
4. Validates the correlation identifier of a non-terminator frame against the
   expected value.
5. Otherwise yields `Ok(frame)`.

The following diagram shows the decision tree inside
`ResponseStream::poll_next`. Entry checks whether the stream is already
terminated; if so it returns `None` immediately. Otherwise the underlying
`Framed` transport is polled. Four outcomes branch from the poll result: (1)
`Pending` — return `Poll::Pending`; (2) `Ready(None)` — set terminated, return
`Err(disconnected)`; (3) `Ready(Err)` — set terminated, return
`Err(transport error)`; (4) `Ready(Ok(bytes))` — enter `process_frame`, which
first attempts deserialization (failure sets terminated and returns
`Err(decode)`). On success it checks `is_stream_terminator`. A terminator whose
identifier is absent or matches the request sets terminated and returns `None`;
one stamped for another request sets terminated and returns
`Err(StreamCorrelationMismatch)`. A non-terminator frame is then checked
against the expected correlation ID, with a mismatch terminating the same way.
If none of those conditions apply it yields `Ok(packet)`.

```mermaid
flowchart TD
    A_start[poll_next called] --> B_checkTerminated{terminated?}
    B_checkTerminated -- yes --> Z_returnNone[Return None]
    B_checkTerminated -- no --> C_pollFramed[Poll client.framed.next]

    C_pollFramed --> D_state{Result}

    D_state -- Pending --> E_pending[Return Poll Pending]

    D_state -- Ready None --> F_connClosed[Set terminated = true]
    F_connClosed --> F1_error[Return Some Err ClientError_disconnected]

    D_state -- Ready Err --> G_transportErr[Set terminated = true]
    G_transportErr --> G1_error[Return Some Err ClientError_from_transport]

    D_state -- Ready Ok bytes --> H_processFrame[process_frame bytes]

    H_processFrame --> I_deserialize{deserialize ok?}
    I_deserialize -- no --> J_decodeErr[Set terminated = true]
    J_decodeErr --> J1_error[Return Some Err ClientError_decode]

    I_deserialize -- yes --> M_checkTerminator{packet.is_stream_terminator?}
    M_checkTerminator -- yes --> M2_checkTermCid{terminator cid absent or matching?}
    M2_checkTermCid -- yes --> N_setTerminated[Set terminated = true]
    N_setTerminated --> O_returnNone[Return None]
    M2_checkTermCid -- no --> L_cidMismatch

    M_checkTerminator -- no --> K_checkCid{received_cid == Some expected_cid?}
    K_checkCid -- no --> L_cidMismatch[Set terminated = true]
    L_cidMismatch --> L1_error[Return Some Err StreamCorrelationMismatch]

    K_checkCid -- yes --> P_yield[Return Some Ok packet]
```

Key design decisions:

- **Concrete type, not boxed `FrameStream`.** Avoids dynamic dispatch and
  lets the borrow checker enforce that only one stream is active at a time.
- **`&mut self` borrowing, not transport splitting.** Splitting `Framed` into
  read and write halves would complicate the API for marginal benefit. Callers
  already cannot do concurrent operations on `&mut self`, so the exclusive
  borrow is natural.
- **Terminator not yielded.** The terminator frame is swallowed by
  `ResponseStream` and the stream returns `None`, matching the server's
  behaviour where `on_command_end` is internal machinery.

### 12.3 Client streaming API surface

Two methods are exposed on `WireframeClient`:

- `call_streaming<P>(request) -> Result<ResponseStream, ClientError>` — sends
  the request, auto-generates a correlation identifier if the request does not
  carry one, and returns a `ResponseStream`. This is the high-level API for the
  common case.
- `receive_streaming<P>(correlation_id) -> ResponseStream` — returns a stream
  for a pre-sent request. This is the low-level API for callers who need to
  send the request separately (for example, via `send_envelope`).

For downstream protocols that need to consume only some frames,
`client::StreamingResponseExt::typed_with` now layers on top of
`ResponseStream`. The mapper contract is explicit:

- `Ok(Some(item))` yields a domain item.
- `Ok(None)` skips a control frame.
- `Err(ClientError)` stops consumption immediately.

This keeps the transport receiver focused on correlation validation, terminator
detection, and back-pressure while giving multiplexed protocol implementations
a small ergonomic layer for typed item consumption.

### 12.4 Error handling

`ResponseStream` surfaces two categories of error:

| Error variant                            | Trigger                                  |
| ---------------------------------------- | ---------------------------------------- |
| `ClientError::Wireframe`                 | Transport or decode failure              |
| `ClientError::StreamCorrelationMismatch` | Frame or terminator carries a foreign ID |

Once the end-of-stream terminator has been received (or a fatal error has
occurred), `ResponseStream` returns `None` on all subsequent polls, following
the standard `futures::Stream` fused-stream convention.

`typed_with` preserves this behaviour. It forwards underlying
`ClientError::Wireframe` and `ClientError::StreamCorrelationMismatch` values
unchanged, and it terminates once the wrapped `ResponseStream` terminates.
Mapper-produced `Ok(None)` values do not affect stream termination; they only
drop the current control frame from the output item stream.

Terminator detection is performed before the data-frame correlation check so
that an end-of-stream frame produced by `stream_end_frame` without a
correlation stamp is handled cleanly. That exemption covers only an absent
identifier. A terminator that carries one must match the request, and a
mismatch terminates the stream with `StreamCorrelationMismatch`; accepting it
would silently truncate the stream and leave the caller unable to tell
truncation from normal completion. Correlation validation is performed on every
non-terminator data frame before it is yielded to the consumer. A mismatch
terminates the stream immediately, because mixed correlation traffic indicates
a protocol violation that cannot be recovered.

### 12.5 Back-pressure

No explicit flow-control messages are needed. Transmission Control Protocol
(TCP) flow control provides natural back-pressure: if the client reads slowly,
the receive buffer fills, the server's send buffer fills, write operations
suspend, and the server stops polling its response stream or channel. This is
consistent with the server-side back-pressure architecture described in Section
3.1.

### 12.6 Interleaved queue parity validation

Roadmap item `16.3.2` is validated by exercising interleaved high- and
low-priority push queues through the client streaming surface. The parity
coverage deliberately uses the same `ConnectionActor`, `FairnessConfig`, and
`PushQueues` machinery as production paths, then feeds the resulting frame
sequence into `ResponseStream`.

Two behavioural guarantees are asserted end-to-end:

- **Fairness parity.** Under a high-priority burst, low-priority frames still
  make forward progress when fairness settings require yielding.
- **Rate-limit symmetry.** A single limiter budget is shared across high and
  low priorities; traffic in one queue cannot bypass limits by switching
  priority.

These checks are covered in both `rstest` unit tests
(`src/client/tests/streaming_parity.rs`) and `rstest-bdd` behavioural scenarios
(`tests/features/client_streaming.feature`), ensuring parity is proven in
white-box and user-observable paths without changing the public client API.

## 13. Interleaved push queue validation

### 13.1 Motivation

The connection actor's biased `select!` loop (Section 3.1) and `FairnessConfig`
counter-based and time-slice yield mechanism must be validated under realistic
interleaved traffic to confirm three properties: fairness (low-priority frames
are eventually delivered during sustained high-priority bursts), rate-limit
symmetry (the shared `leaky_bucket::RateLimiter` enforces identical throughput
caps regardless of which priority queue consumes tokens), and completeness (no
frames are lost when both queues carry traffic simultaneously).

### 13.2 Testing strategy

Unit tests (`tests/interleaved_push_queues.rs`) exercise the `ConnectionActor`
and `PushQueues` under parameterized `FairnessConfig` settings and rate-limiter
configurations using virtual time (`tokio::time::pause`). BDD scenarios
(`tests/features/interleaved_push_queues.feature`) express the same properties
in Gherkin, exercising the actor through fixture-driven world structs.

### 13.3 Design decisions

The rate limiter is shared across both priority queues as a single token bucket
(Section 3.1). This was a deliberate choice: a per-queue limiter would allow
combined throughput to exceed the configured cap. The interleaved tests confirm
that a high-priority push and a low-priority push draw from the same bucket by
verifying that consuming all tokens via one queue blocks pushes on the other.

The fairness counter (`max_high_before_low`) triggers an opportunistic
non-blocking `try_recv` on the low-priority queue after the threshold is
reached. This yields at most one low-priority frame per threshold crossing, not
a full drain, preserving the high-priority bias while preventing starvation.
The interleaved tests verify this interleaving pattern with exact frame
ordering assertions.
