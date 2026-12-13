# Client support in Wireframe

This document proposes an initial design for adding client-side protocol
support to `wireframe`. The goal is to reuse the existing framing,
serialization, and message abstractions while providing a small API for
connecting to a server and exchanging messages.

## Motivation

The library currently focuses on server development. However, the core layers
are intentionally generic: transport adaptors, framing, serialization, routing,
and middleware form a pipeline that is largely independent of server-specific
logic. The design document outlines these layers, which process frames from raw
bytes to typed messages and back[^1]. Reusing these pieces enables the
implementation of a lightweight client without duplicating protocol code.

## Core components

### `WireframeClient`

A new `WireframeClient` type manages a single connection to a server. It mirrors
`WireframeServer` but operates in the opposite direction:

- Connect to a `TcpStream`, applying `SocketOptions` before the handshake.
- Optionally, send a preamble using the existing `Preamble` helpers.
- Encode outgoing messages using the selected `Serializer` and the selected
  `FrameCodec`. The default is `ClientCodecConfig`, which frames with
  `tokio_util::codec::LengthDelimitedCodec` (4‑byte big‑endian prefix by
  default; configurable). Configure the codec’s `max_frame_length` on both the
  inbound (decode) and outbound (encode) paths to match the server’s frame
  capacity; otherwise, frames larger than the configured limit will fail. A
  server that installs its own codec with `WireframeApp::with_codec` is paired
  with a client that passes the same codec to
  `WireframeClientBuilder::with_codec`.
- Decode incoming frames into typed responses.
- Expose async `send` and `receive` operations.

### Builder pattern

A `WireframeClient::builder()` method configures the client:

```rust
use std::net::SocketAddr;

use wireframe::{
    client::WireframeClient,
    serializer::BincodeSerializer,
};

let addr: SocketAddr = "127.0.0.1:7878".parse()?;
let client = WireframeClient::builder()
    .serializer(BincodeSerializer)
    .max_frame_length(1024)
    .connect(addr)
    .await?;
```

The same `Serializer` trait used by the server is reused here, ensuring
messages are encoded consistently while framing is handled by the selected
`FrameCodec`, a length‑delimited codec by default.

### Client configuration reference

| Surface          | API                                          | Default                                                     | Use when                                                                   |
| ---------------- | -------------------------------------------- | ----------------------------------------------------------- | -------------------------------------------------------------------------- |
| Serializer       | `WireframeClient::builder().serializer(...)` | `BincodeSerializer`                                         | Client and server must share a non-default encoding contract.              |
| Codec framing    | `codec_config(ClientCodecConfig)`            | 4-byte big-endian length prefix, 1024-byte max frame length | Align with server `buffer_capacity` and protocol frame size limits.        |
| Frame codec      | `with_codec(F)`                              | `ClientCodecConfig`                                         | The server frames with its own `FrameCodec`.                               |
| Socket tuning    | `socket_options(SocketOptions)`              | OS defaults                                                 | Enable `TCP_NODELAY`, keepalive, or buffer sizing policies.                |
| Preamble payload | `with_preamble(T)`                           | Disabled                                                    | Protocol requires version or capability negotiation before framed traffic. |
| Preamble timeout | `preamble_timeout(Duration)`                 | 10 seconds; `disable_preamble_timeout()` removes it         | Bound a stalled server during the preamble exchange.                       |
| Setup hook       | `on_connection_setup(...)`                   | Disabled                                                    | Store per-connection state for metrics, auth context, or counters.         |
| Teardown hook    | `on_connection_teardown(...)`                | Disabled                                                    | Flush metrics and release per-connection resources on `close()`.           |
| Error hook       | `on_error(...)`                              | Disabled                                                    | Centralize client transport/decode/correlation error reporting.            |
| Tracing config   | `tracing_config(TracingConfig)`              | INFO connect/close, DEBUG data ops, timing off              | Customize tracing span levels and per-command timing.                      |

### Request/response helpers

To keep the API simple, `WireframeClient` offers a `call` method that sends a
message implementing `Message` and waits for the next response frame:

```rust
let request = Login { username: "guest".into() };
let response: LoginAck = client.call(&request).await?;
```

Internally, this uses the `Serializer` to encode the request, wraps the bytes
with the codec's `wrap_payload` and sends the frame, then waits for a frame,
takes its payload with `into_payload_buffer`, and deserializes the response
type.

#### Request/response error mapping

Client request/response failures are mapped to `WireframeError` variants, so
client and server semantics stay aligned:

- Transport failures (socket closure, read/write failures) surface as
  `ClientError::Wireframe(WireframeError::Io(_))`.
- Decode failures after a frame is received surface as
  `ClientError::Wireframe(WireframeError::Protocol(ClientProtocolError::Deserialize(_)))`.

This mapping applies to `receive`, `call`, and envelope-aware receive/call
methods. Serialization failures remain explicit as `ClientError::Serialize(_)`
because they occur before the transport layer is used.

### Streaming parity validation

Client streaming parity is validated against the server's priority queue and
rate-limiter behaviour by driving `ConnectionActor` output through the client
streaming consumer. This avoids duplicating queue logic in client-only test
harnesses and ensures both sides are exercised under the same behavioural
contracts.

The parity checks cover two guarantees:

- Interleaved high- and low-priority pushes maintain fairness under configured
  `FairnessConfig` thresholds.
- Rate limiting remains cross-priority and symmetric, so one priority cannot
  bypass limits imposed on another.

This validation was added for roadmap item `16.3.2` and does not introduce new
public client API methods.

### Fragmentation and message assembly

The client mirrors the server's two large-message layers, both opt-in on
`WireframeClientBuilder`:

- `enable_fragmentation()` or `fragmentation(Some(cfg))` installs transport
  fragmentation. Outbound messages are serialized, decoded into a
  server-compatible `Envelope`, split with the shared `Fragmenter`, and the
  fragment envelopes are written in order. Inbound frames are decoded into
  envelopes and reassembled with the shared `Reassembler` under the configured
  size, concurrency, byte, and timeout bounds. A message that fits in one frame
  keeps its original bytes, so enabling the layer never rewrites an untouched
  frame. The server's `FRAG` marker is reserved while the layer is enabled: a
  payload that begins with a valid fragment header is treated as a fragment,
  matching the server's contract.
- `with_message_assembler()` installs a protocol `MessageAssembler`. It runs
  after transport reassembly and before the caller's type is deserialized,
  using the server's `MessageAssemblyState` admission and continuity rules.

Both layers need serializer-bound envelope operations. The builder captures
them when a layer is installed, so the rest of the client does not restate the
`FrameMetadata` and envelope encode/decode bounds. Changing the serializer
clears the layers; reinstall them on the new builder.

Unary `receive` and `ResponseStream` share one poll-based logical receive path.
It absorbs physical frames until a message completes, sweeps expired partials
before each new frame, and stops after a bounded number of frames per poll,
waking itself when it yields. A partial that reaches its deadline is reported as
`ClientError::AssemblyTimeout`; it is never silently dropped. A fragmented
request that fails after its first frame returns `ClientError::PartialWrite`
and must not be retried on the same connection.

`send_streaming_with_header` complements the existing static-header
`send_streaming`: it calls a header generator once per emitted chunk with the
zero-based index, the chunk length, and an exact final-chunk flag derived from
a one-chunk lookahead inside the operation deadline. The static form keeps its
write-as-you-read behaviour for sources that never report end-of-input.

### In-process server and client pair harness

Roadmap item `17.3.2` adds a reusable harness in `wireframe_testing` that
starts a `WireframeServer` and a connected `WireframeClient` inside one test
process. "In-process" means both sides run in the same process and communicate
over a real loopback TCP socket, keeping compatibility checks honest while
remaining fast and deterministic.

The harness lives in `wireframe_testing::client_pair` rather than the main-crate
`wireframe::testkit` module because the feature is test-only and the companion
crate already owns reusable testing utilities. Placing it there avoids widening
the optional production-crate feature surface without proof that consumers need
it re-exported from `wireframe` itself.

The primary entry point is `spawn_wireframe_pair`, which accepts an app factory
closure and a client-builder configuration closure. Callers that need no client
customization can use `spawn_wireframe_pair_default` instead. The helper
reserves a loopback listener via `unused_listener()`, binds the server through
`WireframeServer::bind_existing_listener`, waits for a readiness signal, and
connects a client. If the client connection fails, the pair stops the server
and awaits its drain before returning the client's own typed error, so a
cleanup failure cannot replace it and no orphaned task or bound listener leaks
into subsequent tests. The returned `WireframePair` exposes the connected
client through `client_mut()` and offers an explicit `shutdown().await` path.
The pair owns no abortable server task: dropping it drops the running handle,
whose `ServerShutdown` control requests shutdown synchronously, and the
listener is released when the accept loops exit.

Streaming responses still borrow the client exclusively through `client_mut()`,
preserving Rust's ownership rules at the call site.

### Caller-supplied connector composition

Roadmap item `17.3.4` adds `spawn_wireframe_server_and_connect` to
`wireframe_testing::server_harness`. It composes the running server with any
protocol-specific client: the caller supplies a `FnOnce(SocketAddr)` returning
a future that resolves to the client, and the helper passes the ready address
to it once. Success transfers the handle and the client together; the client's
close or logout remains the owner's responsibility. The connector, its future,
and the client carry no `'static`, `Send`, `Clone`, or teardown bound.

A connector failure requests the handle's stop and awaits its configured drain,
bounded by the shutdown timeout (five seconds by default), before the helper
resolves. A clean drain returns the connector's own error unchanged; a failed
or timed-out drain returns one contextual `TestError::Msg` that names the
connector failure first and the shutdown failure second, and in-flight work may
outlive the call. The default-client pair shares this ready-handle operation
but projects a dual failure to its historical client error, preserving the
variant existing callers match. Cancelling the helper future while the
connector runs drops the only `RunningWireframeServer` control, which requests
shutdown synchronously; no detached cleanup task exists.

### Implementation decisions

- `connect` accepts a `SocketAddr` so the client can create a `TcpSocket` and
  apply socket options before connecting.
- `ClientCodecConfig` captures the length prefix format and maximum frame
  length, clamping the frame length to match server bounds (64 bytes to 16 MiB).
- The default `max_frame_length` is 1024 bytes to mirror the server builder’s
  default buffer capacity.
- The client is generic over the server's `FrameCodec` contract, with
  `ClientCodecConfig` as the default implementation, so one codec definition
  frames both ends of a protocol. `send_streaming` takes its chunk limit from
  the codec's `max_payload_length`. The pooled client and correlation from
  frame metadata are outside this decision. Client-side fragmentation and
  message assembly are now available as opt-in builder layers; see
  [ADR 0002's 2026-12-07 addendum](adrs/adr-0002-streaming-requests-and-shared-message-assembly.md)
  and
  [ADR 022](adrs/adr-0022-client-frames-with-the-servers-codec-contract.md).

### Connection lifecycle

The client builder exposes lifecycle hooks that mirror the server's hook
system, enabling consistent instrumentation across client and server:

- **Setup hook** (`on_connection_setup`): Runs after TCP connection and
  preamble exchange (if configured) succeed. Returns connection-specific state
  of type `C` stored in the client for the connection's lifetime. The setup
  callback must be an `FnOnce` closure returning a `Future` that produces `C`.

- **Teardown hook** (`on_connection_teardown`): Runs when `close()` is called.
  Receives the state `C` produced by the setup hook. The teardown hook only
  executes if a setup hook was configured and successfully produced state.

- **Error hook** (`on_error`): Runs when errors occur during `send`, `receive`,
  or `call` operations. Receives a reference to the `ClientError` for logging
  or metrics. This hook is independent of the setup/teardown pair.

```rust
use std::sync::atomic::{AtomicUsize, Ordering};

struct SessionState {
    request_count: AtomicUsize,
}

let client = WireframeClient::builder()
    .on_connection_setup(|| async {
        SessionState { request_count: AtomicUsize::new(0) }
    })
    .on_connection_teardown(|state: SessionState| async move {
        println!("Session ended after {} requests",
            state.request_count.load(Ordering::SeqCst));
    })
    .on_error(|err| async move {
        eprintln!("Client error: {err}");
    })
    .connect(addr)
    .await?;

// Use the client...
client.close().await; // Teardown hook invoked here
```

The builder uses a type-changing pattern for `on_connection_setup`: calling it
changes the `C` type parameter from the default `()` to the user's state type.
This ensures type safety—teardown callbacks must accept the exact state type
produced by setup.

For screen readers: the following sequence diagram shows the client connection
lifecycle from connect through teardown.

```mermaid
sequenceDiagram
    participant App as Application
    participant Builder as WireframeClientBuilder
    participant TCP as TcpStream
    participant Hooks as Lifecycle hooks
    App->>Builder: connect(addr)
    Builder->>TCP: apply socket options + connect
    alt preamble configured
        Builder->>TCP: write preamble
        Builder->>Builder: on_preamble_success / on_preamble_failure
    end
    Builder->>Hooks: on_connection_setup
    App->>TCP: send / receive / call
    App->>Hooks: on_error (when operation fails)
    App->>Builder: close()
    Builder->>Hooks: on_connection_teardown
```

### Request hooks

The client supports **request hooks** that fire on every framed outgoing and
incoming frame after the preamble exchange, providing symmetric instrumentation
with the server's `before_send` hook in `src/hooks.rs`. The preamble itself is
never hooked. Each direction has one registration-ordered chain built from two
forms.

**Legacy byte hooks** cannot fail and cannot see connection state:

- **`before_send`**: `Arc<dyn Fn(&mut Vec<u8>) + Send + Sync>`. Invoked after
  serialization, before each frame is written to the transport. Registered via
  `WireframeClientBuilder::before_send()`.
- **`after_receive`**: `Arc<dyn Fn(&mut BytesMut) + Send + Sync>`. Invoked
  after each frame is read from the transport, before deserialization.
  Registered via `WireframeClientBuilder::after_receive()`.

**Contextual hooks** are fallible and receive a frame context:

- **`try_before_send`**: `TryBeforeSendHook<C>`, a
  `Fn(&mut OutboundFrameContext<'_, C>) -> Result<(), ClientHookError>`.
- **`try_after_receive`**: `TryAfterReceiveHook<C>`, a
  `Fn(&mut InboundFrameContext<'_, C>) -> Result<(), ClientHookError>`.

Both context types are opaque and non-exhaustive. They expose `origin()`,
`direction()`, `correlation_id()`, `state()`, `state_mut()`, `payload()`, and a
direction-specific mutable payload accessor. `state()` borrows the value
produced by `on_connection_setup` and is `None` without a setup handler.
`FrameOrigin` is non-exhaustive and currently has `Request`,
`StreamChunk { index }`, `Response`, and `StreamResponse`. `FrameDirection`
distinguishes outbound from inbound.

Hooks are stored in `RequestHooks<C>` (analogous to `LifecycleHooks`), with one
`Vec` per direction whose entries are either a legacy closure or a contextual
closure. The type parameter lets a contextual hook name the connection state
type. `Clone` is implemented manually so `C` need not be `Clone`, and
`retype::<C2>()` retains only legacy entries when `on_connection_setup` changes
the state type. Registering setup after a contextual hook therefore drops that
hook, while legacy hooks keep their registration order.

**Covered paths**:

| Origin                               | Paths                                                                                                              |
| ------------------------------------ | ------------------------------------------------------------------------------------------------------------------ |
| `FrameOrigin::Request`               | `send`, `send_envelope`, `call`, `call_correlated`, and the request in `call_streaming`.                           |
| `FrameOrigin::StreamChunk { index }` | Every `send_streaming` chunk, including the first; `index` counts frames already written in the current operation. |
| `FrameOrigin::Response`              | `receive`, `receive_envelope`, `call`, and `call_correlated`.                                                      |
| `FrameOrigin::StreamResponse`        | Every `ResponseStream` frame, including the terminator; `correlation_id()` is the expected value.                  |

The preamble is never hooked. Outbound hooks run after serialization and before
framing; inbound hooks run after de-framing and before deserialization.

**Rejection and recycling**: A contextual hook returns `ClientHookError` to
reject the frame. The client wraps it in
`ClientError::HookRejected { origin, source }`, runs the error hook exactly
once, and returns the error. Every hook rejection marks the connection
unusable: an earlier hook may have changed the connection state through
`state_mut()`, or state captured in its closure, and the client cannot prove
the peer observed the same state. A pooled client's lease recycles the socket;
a direct client is not closed automatically, so its caller must close and
reconnect. Recycling reruns `on_connection_setup`, which rebuilds the state the
client owns. State captured in a hook closure is shared by every connection
built from the same builder and is never reset by recycling; the users' guide
states the resulting contract for hooks that keep protocol state.

**Stream terminal errors**: `ResponseStream` owns one pending notification
future. A decode error, correlation mismatch, hook rejection, I/O error, or EOF
that terminates the stream arms that future with a cloned `ClientErrorHandler`.
The stream polls it before its terminated fast path and yields the error only
after the handler completes. Dropping the stream early cancels the
notification. The `typed_with` adapter is outside the transport stream, so a
mapper error does not invoke the handler. The pending future is `Send` but not
`Sync`, so `ResponseStream` remains `Send` and `Unpin` but is no longer
unconditionally `Sync`.

**Design rationale — synchronous hooks**: The `ResponseStream::poll_next`
implementation is synchronous (`fn poll_next`). Async hooks would require
spawning tasks or blocking within a poll context, which is unsound. The
server's equivalent `before_send` hook in `src/hooks.rs` is also synchronous
(`FnMut`). Frame-level hooks operate on bytes in memory and do not require I/O.
Users needing async operations (e.g., fetching a token from a remote service)
should perform them in the lifecycle `on_connection_setup` hook and store the
result in connection state, which the synchronous hook can then read. No
concrete case requires an asynchronous hook, so both forms remain synchronous.

**Design rationale — `Arc<dyn Fn>` not `Box<dyn FnMut>`**: Hooks are stored
behind shared references. The existing lifecycle hooks use
`Arc<dyn Fn(...) + Send + Sync>`. `Fn` (not `FnMut`) is required because hooks
are invoked through `&self` methods. Legacy hooks that need mutable state
capture an `Arc<AtomicUsize>` or `Arc<Mutex<_>>`; contextual hooks can mutate
the setup state through `state_mut()`.

**Design rationale — bytes first, metadata later**: Hooks currently operate on
the serialized payload (`&mut Vec<u8>` outgoing, `&mut BytesMut` incoming), not
typed messages. Operating on typed messages would require hooks to be generic
over every message type, making storage impossible without type erasure. The
opaque context is the extension point: roadmap item 12.2.1 adds an editor
accessor for the approved zero-copy byte container, and issue 1027 can add the
typed frame or its metadata through new accessors without changing the hook
signature again.

**Integration points**: `serialize_and_send()` (send_pipeline.rs) dispatches
outbound `Request` hooks for `send()`, `send_envelope()`, and
`call_streaming()`. `send_streaming_inner()` (send_streaming.rs) dispatches
outbound `StreamChunk` hooks. `receive_frame()` (messaging.rs) dispatches
inbound `Response` hooks, and `ResponseStream::poll_next()`
(response_stream.rs) dispatches inbound `StreamResponse` hooks and
terminal-error notifications.

### Tracing instrumentation

Every client operation is wrapped in a `tracing` span with structured fields.
Span levels are configurable per-operation via `TracingConfig`, with sensible
defaults: `INFO` for lifecycle operations (connect, close) and `DEBUG` for
high-frequency data operations (send, receive, call, streaming). When no
`tracing` subscriber is installed, all instrumentation is zero-cost.

**Span hierarchy and field conventions:**

| Operation           | Span name                | Structured fields                          |
| ------------------- | ------------------------ | ------------------------------------------ |
| `connect()`         | `client.connect`         | `peer.addr`                                |
| `send()`            | `client.send`            | `frame.bytes`                              |
| `receive()`         | `client.receive`         | `frame.bytes` (deferred), `result`         |
| `send_envelope()`   | `client.send_envelope`   | `correlation_id`, `frame.bytes`            |
| `call()`            | `client.call`            | `result` (deferred)                        |
| `call_correlated()` | `client.call_correlated` | `correlation_id` (deferred), `result`      |
| `call_streaming()`  | `client.call_streaming`  | `correlation_id`, `frame.bytes` (deferred) |
| `close()`           | `client.close`           | (none)                                     |
| `into_transport()`  | `client.into_transport`  | (none)                                     |

**Per-frame streaming events**: `ResponseStream` emits `tracing::debug!` events
(not spans) on each received data frame and on stream termination:

- `stream frame received` with `frame.bytes`, `stream.frames_received`, and
  `correlation_id`.
- `stream terminated` with `stream.frames_total` and `correlation_id`.

**Per-command timing**: When enabled via `TracingConfig::with_*_timing(true)`,
an additional `tracing::debug!` event recording `elapsed_us` is emitted when
the operation completes. Timing events fire on both success and error paths.
Timing is disabled by default for all operations. The seven independent timing
categories are connect, send (`send`, `send_envelope`), receive (`receive`,
`receive_envelope`), call (`call`, `call_correlated`), streaming
(`call_streaming`), close, and into_transport. Each per-operation setter
changes only its own category, leaving the other six unchanged.
`with_all_timing` sets all seven categories together, and
`with_into_transport_timing` selects the hand-over category, whose
`client.into_transport` span shares the close span level. Internally,
`ClientOperation` identifies a category and `ClientTimingFlags` stores one bit
per operation.

**Design rationale — async-safe span instrumentation**: `Span::enter()` guards
must not be held across `.await` points because a multi-threaded runtime may
poll the future on a different thread, causing the span to be "entered" on the
wrong thread. Client methods use `tracing::Instrument::instrument(span)` to
wrap async futures so the span is entered only while the future is polled and
exited between polls. For purely synchronous sections,
`Span::in_scope(|| { ... })` is the correct pattern. See the
[`tracing::Instrument`][instrument-docs] trait and the
[`#[tracing::instrument]`][attr-docs] attribute for further guidance.

[instrument-docs]: https://docs.rs/tracing/latest/tracing/trait.Instrument.html
[attr-docs]: https://docs.rs/tracing/latest/tracing/attr.instrument.html

**Design rationale — `dynamic_span!` macro**: The `tracing` crate requires
compile-time level constants in `span!` macros. To support user-configurable
levels per operation, a `macro_rules!` macro in `tracing_helpers.rs` matches on
the five `Level` variants, delegating to the corresponding
`tracing::<level>_span!` macro per branch. Each branch has static metadata
while branch selection is dynamic.

**Design rationale — `ResponseStream` events, not spans**: Creating spans inside
`poll_next` is problematic because it is synchronous and called many times.
Events are lightweight and appropriate for per-frame diagnostics.

### Preamble support

The client builder now supports an optional preamble exchange. Use
`with_preamble` to send a typed preamble after TCP connect completes:

```rust
use std::time::Duration;
use futures::FutureExt;

#[derive(bincode::Encode)]
struct ClientHello { version: u16 }

let client = WireframeClient::builder()
    .with_preamble(ClientHello { version: 1 })
    .preamble_timeout(Duration::from_secs(5))
    .on_preamble_success(|_preamble, stream| {
        async move {
            // Read server response, return leftover bytes
            Ok(Vec::new())
        }
        .boxed()
    })
    .on_preamble_failure(|err, _stream| {
        async move {
            eprintln!("Preamble failed: {err}");
            Ok(())
        }
        .boxed()
    })
    .connect(addr)
    .await?;
```

The exchange has a builder-level deadline, `preamble_timeout`, initialized to
`DEFAULT_PREAMBLE_TIMEOUT` (10 seconds). Because the value lives on the builder
rather than on `PreambleConfig`, it applies regardless of whether it is set
before or after `with_preamble`; `disable_preamble_timeout` removes it and the
last setter wins. `with_preamble` still creates a fresh configuration, so it
clears handlers registered for a previous preamble type while keeping the
deadline. The deadline covers the write and reply handler only: TCP connect and
the failure handler run outside it, so callers that need a whole-operation
bound wrap `connect` in an outer timeout.

`on_preamble_reply` is the typed reply-handler form. It reads the server's
response (using `read_preamble` from the preamble module) and returns any bytes
read beyond that response as "leftover" bytes for the framing layer to replay.
An `io::Error` becomes `PreambleExchangeError::Io` and surfaces as
`ClientError::PreambleRead`; a protocol refusal built with
`PreambleExchangeError::rejected` surfaces as `ClientError::PreambleRejected`
with the original error as its source. `on_preamble_success` keeps its
`io::Result` contract and is adapted into the same internal slot, so the two
setters are mutually exclusive and the last one called wins.

Encoding and transport failures are staged separately. A crate-private
`encode_and_write_preamble` helper encodes first, then writes and flushes; the
client maps an encoding failure to `ClientError::PreambleEncode` and a write or
flush failure to `ClientError::PreambleWrite`. The public `write_preamble`
keeps its `EncodeError` signature and its historical indices: zero for a write
failure and the encoded length for a flush failure.

A protocol whose greeting is text, or whose server speaks first, uses
`with_preamble(())` with a reply handler that performs the greeting I/O. The
unit preamble encodes to no bytes, so framing begins immediately after the
handler returns, and the handler's leftover bytes carry any frame that arrived
with the greeting. This is the supported route until RFC 0005's negotiated
transport entry point lands.

### Supplied transports and transport recovery

`for_stream` selects a caller-supplied `AsyncRead + AsyncWrite + Unpin` stream
type, and `connect_with` runs the same client runtime over it. It must be
called before preamble callbacks are registered, because a callback is typed
for the stream it reads from; the builder's stream type otherwise defaults to
`TcpStream`. `into_transport` flushes accepted frames, runs teardown, and
returns the stream with the framing layer's buffered bytes followed by any
unreplayed preamble leftover. The caller then owns the protocol boundary. See
[ADR 0027](adrs/adr-0027-supplied-client-transports-and-post-preamble-handover.md).

The server-side mirror is documented in the
[users' guide](users-guide.md#handing-a-connection-to-a-raw-phase).

## Runnable echo-login example

```rust
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    use wireframe::{
        app::Envelope,
        client::WireframeClient,
        message::Message,
    };

    #[derive(bincode::Encode, bincode::BorrowDecode)]
    struct LoginRequest {
        username: String,
    }

    #[derive(bincode::Encode, bincode::BorrowDecode)]
    struct LoginAck {
        username: String,
    }

    let mut client = WireframeClient::builder()
        .connect("127.0.0.1:7878".parse()?)
        .await?;

    let request = LoginRequest {
        username: "guest".to_string(),
    };
    let envelope = Envelope::new(1, None, request.to_bytes()?);
    let response: Envelope = client.call_correlated(envelope).await?;
    let (ack, _) = LoginAck::from_bytes(response.payload_bytes())?;
    assert_eq!(ack.username, "guest");
    Ok(())
}
```

Run it with the existing echo server example:

```plaintext
# terminal 1
cargo run --example echo --features examples

# terminal 2
cargo run --example client_echo_login --features examples
```

### Troubleshooting

- Frame length mismatches: if the server rejects frames or the client reports
  transport I/O errors on larger payloads, ensure
  `ClientCodecConfig::max_frame_length` matches server `buffer_capacity`.
- Preamble failures: `PreambleTimeout` indicates a stalled handshake,
  `PreambleRead` indicates invalid or misread acknowledgement bytes in the
  reply handler, `PreambleRejected` indicates a protocol-defined refusal,
  `PreambleEncode` indicates an encoding failure, and `PreambleWrite` indicates
  a socket write or flush failure.
- TLS or wrong-protocol mismatches: connecting a plain client to a Transport
  Layer Security (TLS) or other non-Wireframe port usually surfaces as
  `ClientError::Wireframe(WireframeError::Io(_))` after the first request.
- Correlation mismatch: `ClientError::CorrelationMismatch` indicates the
  response envelope did not preserve the request correlation identifier.
- Streaming borrow contention: `ResponseStream` holds `&mut WireframeClient`,
  so parallel `send`/`receive` calls must wait until the stream is dropped or
  drained.
- Typed streaming helpers: `StreamingResponseExt::typed_with` is the
  recommended ergonomic layer for multiplexed protocols that need to skip
  control frames while preserving the underlying `ResponseStream` transport and
  borrow semantics.
- Disconnects during calls: `ClientError::Wireframe(WireframeError::Io(_))`
  usually means peer closure or transport interruption; retry policies should
  treat these as network faults.

## Decision record for 16.4.1

- Decision: treat login acknowledgement in the echo example as the echoed login
  payload decoded as `LoginAck`.
- Rationale: roadmap item 16.4.1 explicitly targets the existing `echo` server.
  The echo server does not synthesize new response payloads, so decoding the
  echoed payload as the acknowledgement provides a runnable, typed, end-to-end
  demonstration without introducing server-only behaviour.

## Decision record for 17.2.1

- Decision: ship client pooling as a hybrid of `bb8` and Wireframe-owned slot
  admission.
- Implementation split:
  - each physical socket is backed by a dedicated `bb8` pool with
    `max_size = 1`;
  - `WireframeClientPool` owns multiple such slots, one per physical socket;
  - `PooledClientLease` forwards request methods (`send`, `receive`, `call`,
    `send_envelope`, `receive_envelope`, `call_correlated`) through its slot
    rather than dereferencing to a long-lived mutable `WireframeClient`.
  - Each `ManagedClientConnection` owns its client in an `Option`. Teardown
    takes that client exactly once, and later `client_mut` calls return a
    disconnection error. Drop schedules `close()` on the current Tokio runtime;
    without one, it creates a current-thread runtime and runs close
    synchronously, allowing teardown hooks to run in either context.
- Rationale: this keeps socket lifecycle, reconnect, and idle recycle on
  battle-tested `bb8` machinery while preserving explicit Wireframe control
  over how many operations may target one warm socket.
- Preamble lifecycle:
  - preamble exchange runs once when `connect_pool` creates each physical
    socket;
  - warm reuse keeps the negotiated socket and does not replay preamble;
  - if a slot is idle past its configured timeout, the next checkout lazily
    recycles the socket and reruns the preamble.
- Cancellation safety:
  - each checked-out connection remains guarded until its operation completes;
    dropping an in-flight operation marks the socket broken before it can
    return to the pool;
  - cancelling a checked-out operation clears the lease's pending-response
    count and releases the lease-owned protocol permit, so the same retained
    lease and other leases on the slot can make progress; the replacement
    socket reruns the preamble and setup hooks;
  - cancelling a checkout that was blocked while a split-phase reply is still
    pending keeps the reservation, because the lease still owns that reply;
  - completed operations disarm that guard, then the existing recyclable-error
    policy decides whether a failed socket must be discarded;
  - a lease tracks successful split-phase sends until matching receives
    complete, and marks the slot for discard if the lease is dropped with a
    response still pending;
  - while that response is pending, the lease holds the slot's protocol gate
    so another lease cannot check out the same socket, and the idle-recycle
    decision does not replace a socket whose reply is still expected;
  - a whole-request call on that lease while a response is pending returns a
    disconnection error, schedules the socket for discard on the next checkout,
    and records the `response_pending` discard reason.
- Admission semantics:
  - `max_in_flight_per_socket` is an admission budget, not a promise of
    parallel writes on one transport;
  - leases may coexist up to that budget, but actual socket I/O remains
    serialized by the slot's single checked-out client connection;
  - `max_waiters` separately bounds acquisitions queued in the scheduler's
    policy queues; saturation is rejected before socket access;
  - once a lease owns a split-phase response, its protocol gate reserves the
    socket until receive completes or dropping the lease schedules a discard.
    This response-ownership rule composes with waiter admission and does not
    change its count.
- For screen readers: the following flowchart shows how
  `WireframeClientPool::acquire()` selects a slot, enforces the per-socket
  admission limit, decides between warm reuse and idle recycle, reruns the
  preamble only for recycled or newly opened sockets, and returns a
  `PooledClientLease` whose drop releases the permit and refreshes slot usage
  time.

```mermaid
flowchart TD
    A[Start acquire on WireframeClientPool] --> B[Select PoolSlot]
    B --> C[Try to obtain in-flight permit]
    C -->|no permit available| D[Wait or fail according to policy]
    C -->|permit acquired| E[Check if slot has existing client]
    E -->|no client| F[Open new TcpStream]
    E -->|client exists| G[Compute elapsed_idle = now - last_used]

    G -->|elapsed_idle > idle_timeout| H[Recycle socket]
    G -->|elapsed_idle <= idle_timeout| I[Reuse existing client]

    H --> J[Close existing client and TcpStream]
    J --> F

    F --> K[Run preamble on new TcpStream]
    K --> L[Construct new WireframeClient]
    L --> M[Store client in slot and set last_used = now]

    I --> N[Update last_used = now]

    M --> O[Create PooledClientLease for slot]
    N --> O
    O --> P[Return PooledClientLease to caller]
    P --> Q[On lease drop, release permit and update last_used]
    Q --> R[End]
```

- Follow-up posture: if future roadmap items require deeper multiplex fairness
  or true per-socket concurrent transport use, revisit this boundary and decide
  whether to extend or replace the slot wrapper.

**Annotation (2026-11-22):** Since
[#647](https://github.com/leynos/wireframe/issues/647), the first steps of the
flowchart above run inside the pool's persistent scheduler task rather than in
the calling task: `acquire()` sends a command, and the scheduler rotates the
slots and grants the in-flight permit before replying. The `bb8` checkout,
preamble, idle recycle, and lease-drop steps are unchanged. See
[ADR 013](adrs/adr-0013-single-owner-client-pool-scheduler-and-slot-graph.md)
for the accepted ownership model.

**Annotation (2026-12-04):** Since
[#945](https://github.com/leynos/wireframe/issues/945), `acquire()` grants from
the calling task when no actor-routed acquisition is in flight, rather than
sending a command for every acquisition. The caller probes the rotated slot
permits, then re-checks the pending gate, lifecycle, and shutdown flag before
building a lease, so the grant cannot overtake a queued waiter. The mailbox
command and actor-side slot rotation described above remain the slow path and
still own admission, fairness, the permit race, and shutdown. The `bb8`
checkout, preamble, idle recycle, and lease-drop steps are unchanged either way.

For screen readers: the following flowchart shows the two acquisition routes
that `PoolHandle::acquire` selects between.

```mermaid
flowchart TD
    A[Start PoolHandle acquire] --> B{Lifecycle running, shutdown clear, no pending acquisition?}
    B -->|no| E[Send Acquire command to scheduler]
    B -->|yes| C[Probe rotated slot permits]
    C -->|no permit| E
    C -->|permit taken| D[Post-probe re-check of gate, lifecycle, shutdown]
    D -->|still clear| F[Build PooledClientLease for the caller]
    D -->|changed| G[Drop permit and take the slow path]
    G --> E
    E --> H[Actor admits and queues the request]
    H --> I[Actor sweeps permits or races the blocked slots]
    I --> J[Reply with a lease or a typed error]
    F --> K[Return lease]
    J --> K
```

In text: when the pool is running, not shut down, and no acquisition is
pending, the caller probes the rotated slot permits. If it takes one, it
re-checks the same conditions and only then builds the lease. Any change
rejects the grant, returns the permit, and routes the caller through the
scheduler. Otherwise the scheduler admits the request to its fairness queue,
sweeps or races for a permit, and replies with a lease or a typed error.

## Decision record for 17.3.1

- Decision: ship streaming-response consumption as a trait plus adaptor stream
  instead of a macro-first API.
- Rationale: `StreamingResponseExt::typed_with` keeps ordinary Rust control
  flow visible, makes the "map frame to optional item" contract explicit, and
  lets downstream protocols skip control frames without reimplementing the same
  `while let Some(result)` loop around `ResponseStream`.
- Constraint preserved: the helper remains additive. It wraps
  `ResponseStream`, so correlation validation, terminator handling, transport
  back-pressure, and the exclusive `&mut WireframeClient` borrow all continue
  to behave exactly as the base streaming API documents.

## Decision record for 17.2.2

- Decision: `PoolHandle` represents the fairness identity of one logical
  session, not affinity to one physical socket.
- Rationale: callers needed a durable identity so repeated pooled acquisition
  by one busy workflow could not crowd out other waiting workflows. Tying the
  handle to fairness instead of socket ownership preserves warm-socket reuse
  without implying transport pinning.
- Scheduling model:
  - `WireframeClientPool` owns the shared `PoolCore` and exactly one
    persistent scheduler task;
  - `pool.handle()` synchronously allocates one stable logical-session ID and
    returns a cloneable command handle; it performs no scheduler work;
  - `PoolHandle::acquire()` is a mailbox command to the scheduler task, which
    owns the fairness queues and obtains a real slot permit before waking the
    chosen handle.
- Fairness distinction:
  - slot rotation still decides which physical socket to try first across the
    pool's warm connections;
  - handle fairness decides which logical session receives the next lease when
    contention exists.
- Policy set:
  - `PoolFairnessPolicy::RoundRobin` is the default because it gives stable
    logical sessions turns in rotation under repeated contention;
  - `PoolFairnessPolicy::Fifo` is available when callers want blocked handles
    served strictly in arrival order.
- API boundary:
  - `PoolHandle` exposes fair `acquire()` plus safe whole-operation helpers
    such as `call()`;
  - `PooledClientLease` remains the low-level surface for split-phase workflows
    (`send` followed later by `receive`) because the pool still does not
    demultiplex arbitrary responses across shared handles.
- Back-pressure posture:
  - handle fairness is additive above the existing slot-permit budget;
  - the scheduler never bypasses `max_in_flight_per_socket`, serialized socket
    access, or idle recycle behaviour inherited from `17.2.1`.

**Annotation (2026-12-04):** Since
[#945](https://github.com/leynos/wireframe/issues/945), the scheduling-model
bullet that calls every `PoolHandle::acquire()` a mailbox command describes
only the slow path. An uncontended acquisition probes the rotated slot permits
from the calling task and re-checks the pending gate before granting, so it
cannot overtake a handle already in the fairness queues. Fast grants do not
register the handle, so `Drop` sends `DeregisterHandle` only after a mailbox
acquisition. The fairness policy still decides the rotation among waiting
handles; a fast grant occurs only while that queue is empty. See the
[ADR 013 amendment](adrs/adr-0013-single-owner-client-pool-scheduler-and-slot-graph.md#amendment-2026-12-04-caller-side-immediate-grant-945)
for the gate and linearization argument.

### Bounded waiter admission

`ClientPoolConfig::max_waiters` bounds pending acquisitions independently of
the socket and per-socket in-flight limits. It defaults to `64`; values below
one are clamped to `1`. Before admission, the scheduler task removes requests
whose oneshot receivers were cancelled and counts the requests still queued
under either fairness policy. A caller holds no queue slot while its permit
race is outstanding: the task owns that race, and a waiter is dequeued only
when a permit is actually handed to it.

Once the limit is full, `WireframeClientPool::acquire` and
`PoolHandle::acquire` return `ClientError::PoolSaturated { limit }`
immediately. This rejection involves no socket and does not mark a connection
for recycle. An acquire deadline remains future scheduler-actor work.

For screen readers: this sequence diagram follows a caller acquiring a pool
lease. `PoolHandle::acquire` sends an `Acquire` command to the pool's single
scheduler task and awaits a one-shot reply. The task admits the request to the
configured fairness queue and sweeps the rotated slots for a free permit. If
one is available it builds a lease and sends it to the waiter the policy
selects, which may be an earlier queued session rather than this caller. If
every slot is blocked the task starts at most one asynchronous permit race and
continues serving its mailbox. A lease drop releases a permit that the race
observes; the task then resumes its sweep. Pool closure resolves queued and
later commands with `PoolClosed`, and an abnormal task termination resolves
them with `SchedulerFailed`.

```mermaid
sequenceDiagram
    participant Caller
    participant Handle as PoolHandle
    participant Task as SchedulerTask
    participant Core as PoolCore

    Caller->>Handle: acquire()
    Handle->>Task: Acquire { handle_id, reply }
    Task->>Task: prune and admit waiter
    Task->>Core: try_acquire_permit() over rotated slots
    alt permit available
        Core-->>Task: slot index and permit
        Task->>Task: take_next_waiter(policy)
        Task-->>Handle: send(Ok(lease))
        Handle-->>Caller: lease
    else every slot blocked
        Task->>Core: acquire_slot_permit() race
        Note over Task,Core: at most one race per pool
        Core-->>Task: permit when a lease is dropped
        Task->>Task: take_next_waiter(policy)
        Task-->>Handle: send(Ok(lease))
        Handle-->>Caller: lease
    end
```

_Figure 1: Client-pool waiter acquisition through the persistent scheduler._

For screen readers: this sequence diagram shows bounded waiter admission. The
task prunes cancelled waiters before counting the requests still queued. If the
count has reached `max_waiters`, the task answers the command with
`PoolSaturated { limit }`. Otherwise it registers the logical handle, queues
the request under the fairness policy, and the grant sweep may satisfy it
immediately. The command mailbox itself is unbounded, but admission is not: a
caller only occupies a counted queue slot after this check passes, and a
cancelled waiter stops occupying one.

```mermaid
sequenceDiagram
    actor Caller
    participant Handle as PoolHandle
    participant Task as SchedulerTask
    participant Slot as SlotPermits

    Caller->>Handle: acquire()
    Handle->>Task: Acquire { handle_id, reply }
    Task->>Task: prune_cancelled_waiters()
    Task->>Task: waiter_count()
    alt waiter limit reached
        Task-->>Handle: send(Err(PoolSaturated { limit }))
        Handle-->>Caller: PoolSaturated { limit }
    else waiter admitted
        Task->>Task: enqueue under fairness policy
        Task->>Slot: try_acquire_permit()
        alt permit available
            Slot-->>Task: slot index and permit
            Task-->>Handle: send(Ok(lease))
            Handle-->>Caller: pooled lease
        else every slot blocked
            Task->>Slot: acquire_slot_permit() race
            Slot-->>Task: slot index and permit on release
            Task-->>Handle: send(Ok(lease))
            Handle-->>Caller: pooled lease
        end
    end
```

_Figure 2: Bounded waiter admission and saturation rejection._

For screen readers: the sequence shows the scheduler task asking `PoolCore` to
acquire a slot permit. The core obtains the rotated slot order and probes each
slot. If a permit is available, it returns immediately. If every slot is
blocked, it races futures that borrow the stable slots; the first completed
acquisition returns its slot index and permit, then dropping the stream cancels
the losing acquisitions. The core returns the slot and permit or a
connection-level error, which the task treats as an unrecoverable scheduler
fault and reports to every queued waiter.

```mermaid
sequenceDiagram
    participant Scheduler
    participant PoolCore
    participant PoolSlot
    participant FuturesUnordered

    Scheduler->>PoolCore: acquire_slot_permit()
    PoolCore->>PoolCore: ordered_slot_indices()
    PoolCore->>PoolSlot: try_acquire_permit() for rotated slots
    alt permit available
        PoolSlot-->>PoolCore: OwnedSemaphorePermit
    else every slot blocked
        PoolCore->>FuturesUnordered: push borrowed slot acquisitions
        FuturesUnordered->>PoolSlot: acquire_permit() for each slot
        PoolSlot-->>FuturesUnordered: first available permit
        FuturesUnordered-->>PoolCore: slot_index and permit
        PoolCore->>FuturesUnordered: drop(pending)
    end
    PoolCore-->>Scheduler: SlotPermit or disconnected
```

_Figure 3: Rotated slot-permit probing and the borrowed blocked-slot race._

## Decision record for 17.4.2

- Decision: document only the currently reachable troubleshooting surface for
  client preamble failures.
- Rationale: `ClientError::PreambleWrite` exists in the public enum, but the
  current preamble path calls `write_preamble(...)`, which returns
  `bincode::EncodeError` and therefore reports write-side failures via
  `ClientError::PreambleEncode`. The user guide and design notes should reflect
  current observable behaviour until the implementation exposes a dedicated
  write variant.
- Decision: frame TLS guidance as wrong-protocol troubleshooting, not as a
  built-in client capability.
- Rationale: roadmap item `18.3.1` still tracks first-party TLS guidance or
  middleware, so roadmap item `17.4.2` should help users diagnose a TLS port
  mismatch without implying native TLS transport support already exists.

### Addendum, 2026-12-07

The first decision above is superseded. The client preamble exchange now stages
encoding separately from socket I/O: a write or flush failure is reported as
`ClientError::PreambleWrite` and only an encoding failure remains
`ClientError::PreambleEncode`. The troubleshooting guidance may rely on
`PreambleWrite` again.

## Native correlation and multiplexed sessions

`WireframeClient` remains a sequential, envelope-correlated client. Its
correlated helpers read `Packet::correlation_id` from the serialized message
and borrow the client mutably for the whole exchange. The pool multiplies
sockets rather than requests per socket, and it does not demultiplex replies
across shared handles.

Protocols such as Hotline, Modbus TCP, Kafka, DNS, SMB2, and 9P instead carry
the correlation key in the frame header and may answer several requests on one
connection. Some bind a session to that connection, so additional sockets
cannot substitute for concurrent requests. `client::multiplex` is the interim
initiating-role API for those protocols. It is additive: the sequential client,
its builder, `ResponseStream`, `call_correlated`, and the pool are unchanged.

### Adapter boundary

`FrameCorrelation` owns the protocol-specific decisions. It names the codec's
frame type and an associated key type, stamps a key into an outbound frame's
native metadata, and returns the key of an inbound reply (or `None` when the
frame is not a reply candidate). The payload is never rewritten, and the key is
never cast or hashed into `u64`, which keeps the adapter consistent with RFC
0003's native-identifier rule. The trait is independent of `Packet`, `Envelope`
and the bincode serializers. One adapter instance is shared by the driver and
every handle, so state it keeps is seen by both directions.

### Driver, handles and the pending table

`multiplex(stream, codec, adapter, config)` returns a cloneable
`MultiplexHandle` and a `MultiplexDriver`. The host runs the driver, normally
in its own task. The driver is the session's sole reader, writer and
correlation owner. It frames through the supplied `FrameCodec` only and runs
none of `WireframeClient`'s byte, lifecycle or error hooks, so the host must
complete any preamble before handing over the stream.

Each call registers its key before submission, and the pending table enforces
three rules in a fixed order: a closed session is rejected first, a duplicate
key second, and the `max_pending` bound third. Registering before submitting
lets the driver distinguish a request whose waiter is still present from one
that was dropped while queued.

Entries move through three states:

- **Queued** until the driver is about to write the request.
- **Published** once the driver marks it under the table lock, immediately
  before the write. The mark is what makes the request potentially visible to
  the peer.
- **Abandoned** when the waiter goes away after publication. The key is
  retained until its reply arrives or the session closes, so a late reply
  cannot reach a new request that reused the key. A waiter dropped while still
  queued removes its entry instead, and the driver skips the write.

The publication race therefore resolves in one direction: a waiter can vanish
between registration and the write, and the driver's mark either observes the
entry and writes, or finds it gone and skips. An entry cannot be abandoned
before it is published.

Each registration also carries an identity, because a queued command can
outlive the registration that created it: the waiter is dropped, its key is
released, and a new request claims the same key. The driver publishes only the
registration named by the command, and a waiter abandons only the registration
it owns. A stale command is therefore skipped even when its key is live again,
and a late waiter drop cannot touch the replacement.

Occupancy includes abandoned keys, so `pending_count` is an admission figure and
`max_pending` bounds memory as well as concurrency. A reply removes its entry,
including an abandoned one. Frames that carry no reply key, or a key with no
deliverable waiter, are discarded and counted by `unmatched_frames`. The driver
does not guess whether such a frame is a notification or a reply with a missing
key; classification belongs to issue #1028.

### Settlement

The driver settles every retained waiter exactly once. It ends on peer EOF, a
decode or write failure, an explicit `close()`, or the loss of every handle
once no retained entry remains. Handle loss is signalled independently of
command consumption, so a blocked write cannot hide it, and the driver keeps
reading until the last abandoned key retires or another termination event
arrives. In each case it settles the table, shuts down the write half, and
returns an error only for a transport or codec failure. A drop guard settles
the table if the host drops or aborts the driver future, so neither
cancellation nor task shutdown can strand a waiter.

Settlement reports `ClientError::SessionClosed { published }`. The flag is
state-derived: a queued entry was never written, while a published or abandoned
entry may have reached the peer. A caller can retry an unpublished request
without protocol-level duplicate risk and must treat a published one as
possibly executed. `close()` also fences admission immediately, so a call that
starts after the close fails with `published: false` rather than waiting for
the driver. The fence wins over racing work: it prevents a queued request from
being published and a ready reply from being delivered, so those entries settle
through `settle_all` instead.

The caller owns key allocation and reuse. The session validates neither width
nor wrap-around, and it does not skip reserved values; those policies belong to
the protocol adapter.

### Instrumentation

Each call runs under a fixed `debug`-level `multiplex_call` span carrying the
correlation key and the `ok` or `err` result. The driver runs under a
`multiplex_session` span and records its result. Read, decode and write
failures are logged at `warn`, and the bounded-label counter
`wireframe_multiplex_session_terminations_total{reason}` distinguishes peer
EOF, explicit close, handle loss, read failure, write failure and a dropped
driver. Multiplex sessions do not take a `TracingConfig`; that configuration
remains specific to the sequential `WireframeClient`.

### Relationship to the RFC 0004 driver

This is an interim initiating-role API, not a second general driver. RFC 0004
proposes a role-neutral duplex session driver with bounded submission handles
for both initiating and accepting peers; roadmap items 21.2.2 and 21.8.5 track
it. That driver could absorb this model or supersede it, in which case
`MultiplexHandle` would become a compatibility facade or be removed.

Issue #1027 (framing `WireframeClient` with any `FrameCodec`) is a separate
prerequisite for the envelope path and does not block this API. Issue #1028
(delivering unsolicited inbound frames) adds opt-in routed operations on the
sequential `WireframeClient`; it does not provide unsolicited delivery for
`MultiplexDriver`, which remains a separate reader and counts frames that have
no deliverable waiter.

## Unsolicited inbound frames and stream terminator correlation

Issue [#1028](https://github.com/leynos/wireframe/issues/1028) records that a
server can push frames no request asked for, while the strict client methods
consume exactly one frame or end on the first different identifier. The existing
`call_correlated`, `call_streaming`, and `call` behaviour is unchanged.

### Context

- `call_correlated` reads one frame and returns `CorrelationMismatch` when it
  is not the reply; the packet is neither returned nor queued.
- `ResponseStream` marks `StreamCorrelationMismatch` and terminates on a frame
  with a different identifier.
- `call` takes the next frame unconditionally.
- The server documents the opposite expectation: every connection has push
  queues, pushes are written alongside replies and between streamed frames, and
  a `None` correlation identifier means an unsolicited event.

The parity tests that appeared to cover pushes stamp every pushed frame with
the active stream's identifier, so the client saw them as ordinary stream data.
Tests with any other identifier assert failure.

### Options

1. **Return the mismatching packet inside the error.** This preserves the
   packet but only for the one frame the operation was reading. A stream still
   cannot continue after it, callers must match an error to recover a normal
   message, and the next operation has no place to put an earlier push.
   Rejected.
2. **Classify before correlation and deliver to a bounded sink.** This keeps
   the pull-driven client and makes the behaviour explicit. Chosen as the
   interim contract.
3. **Move `WireframeClient` onto RFC 0004's duplex session driver.** This is
   the long-term direction, but it changes the client's ownership and
   scheduling model and does not deliver the existing client's behaviour
   sooner. Not attempted in this change.

### Decision

- Add opt-in `call_correlated_routed` and `call_streaming_routed` operations.
  Each borrows a caller-owned `UnsolicitedRouter` for the duration of the
  operation. The strict methods are untouched.
- The router holds a protocol-supplied `InboundClassifier` and a bounded
  `tokio::sync::mpsc` sink. A classifier returns `Reply`, `Unsolicited`, or
  `Ignore` for the decoded packet and the in-flight identifier.
- Classification happens **before** correlation rejection. A reply-classified
  packet is handed back to the existing `Some(expected)` check. Unsolicited
  packets are delivered with `try_send`; ignored packets are consumed. The
  operation keeps reading until its reply arrives.
- The bundled `CorrelationClassifier` classifies terminators and frames
  carrying `Some(expected)` as replies. Protocols whose identifiers can
  coincide supply a classifier over their reply marker or message type;
  Wireframe learns no protocol's notification vocabulary.
- Each routed operation is a single outstanding exchange. The router is
  per-operation, so several concurrent outstanding requests remain the separate
  request tracked by issue
  [#1029](https://github.com/leynos/wireframe/issues/1029).

### Overflow policy

Delivery is fail-fast. `try_send` never blocks the reader, so a slow or absent
application cannot stall the connection. On `Full` or `Closed`:

- the router retains the rejected packet in a rejection slot;
- the operation returns `ClientError::UnsolicitedSink` carrying
  `UnsolicitedSinkError::Full` or `Closed`;
- the connection is marked unsafe for pooled reuse because a frame left the
  wire without reaching the application; and
- the next routed operation returns `RejectedPending` without sending until
  `take_rejected()` recovers the packet.

A retained packet does not by itself damage the transport, so `RejectedPending`
does not require recycling on a fresh connection. After `Full` or `Closed`,
`take_rejected()` still recovers the packet, but the reply the operation was
waiting for may remain unread; reconnect before another exchange. A
zero-capacity channel is rejected at construction: constructors take
`NonZeroUsize`.

### Per-poll budget

`RoutedResponseStream` consumes at most `MAX_ROUTED_FRAMES_PER_POLL` frames in
one `poll_next` call. On reaching the budget it calls `wake_by_ref` and returns
`Pending`, so a sustained push burst yields to the executor rather than
monopolizing it. A terminal error — including a sink failure — is yielded only
after the client's `on_error` handler completes, matching `ResponseStream`; the
error is yielded once and then the stream is fused.

### Stream terminator correlation (#833)

Issue [#833](https://github.com/leynos/wireframe/issues/833) landed before this
change and applies the same terminator contract to the legacy `ResponseStream`:
a terminator is accepted when it carries no identifier or the request's own,
and one stamped for a different request yields `StreamCorrelationMismatch`. The
routed path uses that rule unchanged.

The table's routed outcomes apply only when the classifier returns `Reply`.
With the bundled classifier, a non-terminator carrying `None` is unsolicited
and is delivered to the sink instead.

| Reply terminator identifier          | Routed stream result        | Legacy stream result        |
| ------------------------------------ | --------------------------- | --------------------------- |
| `Some(expected)`                     | Ends cleanly                | Ends cleanly                |
| `None`                               | Ends cleanly                | Ends cleanly                |
| `Some(other)`                        | `StreamCorrelationMismatch` | `StreamCorrelationMismatch` |
| Non-terminator, not `Some(expected)` | `StreamCorrelationMismatch` | `StreamCorrelationMismatch` |

The absent-identifier case stays clean because `stream_end_frame` has no
per-request correlation to stamp; only a different identifier can end the wrong
response. `call_correlated_routed` still requires `Some(expected)` for its
single reply, including a terminator.

### Consequences

- **Idle delivery.** A client with no operation in flight still reads pushed
  frames through `receive_envelope`; the routed sink is only populated while a
  routed operation is reading. `receive_streaming` remains a strict stream, so
  an identifier-less push is a correlation mismatch to it rather than an idle
  notification.
- **Concurrency.** Routed operations serialize on `&mut self`, exactly as the
  strict methods do. Routing does not add multiplexing.
- **Back-pressure.** Stream reads still propagate TCP back-pressure. The
  unsolicited sink is deliberately not back-pressuring: it is bounded and
  fail-fast, with recovery through `take_rejected()` and reconnection.
- **Pooled leases.** `PooledClientLease` checks out a socket per operation and
  never exposes a `WireframeClient`, so it cannot hold a router across calls.
  Routed operations are unavailable through leases; use a dedicated client. A
  lease's split-phase receive cannot tell a push from the reply and releases
  the reply reservation on a successful receive, so it is not a substitute.
- **Strict methods.** `call`, `call_correlated`, `call_streaming`, and
  `receive_streaming` retain their published behaviour and error variants.

[RFC 0004](rfcs/rfc-0004-duplex-session-driver.md) remains the long-term
direction. The classifier contract is a candidate input to RFC 0003's adapter
classification; the migration decision for `WireframeClient` itself is open.

## Future work

This initial design focuses on a basic request/response workflow. Future
extensions might include:

- Middleware support for outgoing and incoming frames.
- Extended per-socket multiplex control beyond the initial hybrid pool layer.
  The interim `client::multiplex` session now covers several outstanding
  requests on one connection, and a role-neutral RFC 0004 driver may supersede
  it.
- Helper traits for streaming or multiplexed protocols.

By leveraging the existing abstractions for framing and serialization, client
support can share most of the server’s implementation while providing a small
ergonomic API.

[^1]: See
      [wireframe router design](rust-binary-router-library-design.md#implementation-details).
