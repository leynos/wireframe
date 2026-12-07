# Server configuration

`WireframeServer` provides a builder API for adjusting runtime behaviour. The
server employs a typestate (from `Unbound` to `Bound`) to ensure that binding
occurs before runtime: unbound servers do not expose `run` methods. This guide
covers server configuration, including accept backoff and connection preambles.

<!-- tested-example: configuration-001 -->
```rust,no_run
use wireframe::{
    app::WireframeApp,
    serializer::BincodeSerializer,
    server::WireframeServer,
};

# #[tokio::main]
# async fn main() -> Result<(), wireframe::server::ServerError> {
let server = WireframeServer::new(|| WireframeApp::<BincodeSerializer>::default())
    .bind(([127, 0, 0, 1], 0).into())?;
server.run().await?;
# Ok(())
# }
```

## Binding flow

The sequence below details how a server binds to an address, prepares its
application, installs its accept loops, and signals readiness once those
workers exist. Readiness does not mean the listener has accepted a connection.

<!-- tested-example: configuration-002 -->
```mermaid
sequenceDiagram
  autonumber
  actor Caller
  participant WS as WireframeServer<F,T,Unbound>
  participant OS as StdTcpListener
  participant Helper as bind_to_listener
  participant Tokio as TcpListener::from_std
  participant WSB as WireframeServer<F,T,Bound>
  participant Factory as AppFactory
  participant Prepared as Arc<PreparedApp>
  participant Workers as Accept loops
  participant Ready as oneshot::Sender<()>
  participant Hooks as Preamble handlers

  Caller->>WS: bind(addr)
  WS->>OS: create StdTcpListener
  WS->>Helper: bind_to_listener(OS)
  Helper->>OS: set_nonblocking(true)
  Helper->>Tokio: from_std(OS)
  Helper->>Hooks: register preamble success/failure
  Helper->>Ready: store readiness sender
  Helper-->>WSB: return Bound server
  WSB-->>Caller: Bound instance

  Caller->>WSB: run_with_shutdown()
  WSB->>Factory: build() once
  Factory-->>WSB: WireframeApp
  WSB->>Prepared: prepare().await
  Prepared-->>WSB: immutable prepared root
  WSB->>Workers: spawn with shared root
  WSB->>Ready: send readiness
  Workers->>Hooks: process preamble events
  note over Prepared,Workers: Accept loops are spawned after preparation, then readiness is signalled
```

_Figure 1: Server binding, application preparation, worker startup, and
readiness signalling._

The server evaluates `WireframeServer::new`'s factory once per
`run_with_shutdown` invocation, prepares the resulting application once, and
shares one immutable prepared root between accept loops and connection tasks.
`WireframeServer::from_app(app)` follows the same preparation path for an
already-built application. Readiness is signalled only after that preparation
succeeds and all worker tasks have been installed. Put connection-specific
state in lifecycle setup state `C` through `on_connection_setup`, rather than
rebuilding the application graph for each connection.

## Accept loop backoff

The accept loop retries failed `accept()` calls using exponential backoff.
`accept_backoff(cfg)` sets both bounds using a `BackoffConfig` value. The
builder normalizes the supplied configuration via `BackoffConfig::normalized`,
so out-of-range values are adjusted rather than preserved:

- `initial_delay` – starting delay for the first retry, clamped to at least 1
  millisecond.
- `max_delay` – maximum delay for retries, never less than `initial_delay`.

### Behaviour

- If `initial_delay` exceeds `max_delay`, the values are swapped.
- `max_delay` is raised to match `initial_delay` when required.

### Example

<!-- tested-example: configuration-003 -->
```rust
use std::time::Duration;

use wireframe::{
    app::WireframeApp,
    serializer::BincodeSerializer,
    server::{BackoffConfig, WireframeServer},
};

let cfg = BackoffConfig {
    initial_delay: Duration::from_millis(5),
    max_delay: Duration::from_millis(500),
};

let server = WireframeServer::new(|| WireframeApp::<BincodeSerializer>::default())
    .accept_backoff(cfg);
```

## Preamble handling

Servers that expect a preamble can bound how long they wait for it and decide
what to do when decoding fails. Every server starts with a 10-second deadline,
exposed as `wireframe::server::DEFAULT_PREAMBLE_TIMEOUT`, which wraps
`read_preamble` in a timeout. `preamble_timeout(Duration)` replaces that
deadline; values below 1 ms are clamped to 1 ms, so `Duration::ZERO` still
leaves a usable bound. The last configuration call wins.

`disable_preamble_timeout()` removes the deadline entirely. Use it only when a
peer legitimately needs unbounded waiting, because a peer that never sends a
preamble otherwise keeps its connection task alive indefinitely. It does not
delay a server stop: the handshake read is raced against the stop token, which
releases the socket and the connection task.

The opt-out does not by itself make the server speak first. A non-empty
preamble is read before the server writes anything, so a server-first protocol
whose preamble is non-empty still needs its greeting from an outer layer that
runs before the preamble read. With the default bincode decoder, a preamble
that encodes to no bytes, such as a unit `()`, is decoded from an empty buffer
without reading from the peer, so the default deadline is never reached and the
connection proceeds straight to application handling. Only a non-empty preamble
makes the default decoder wait for the client. A typed decoder registered with
`with_preamble_decoder` follows its own decode steps: if it returns
`PreambleDecodeStep::NeedMore` for an empty buffer, the framework reads from
the client and the server waits.

The deadline covers only the preamble read: the success and failure callbacks
and application message handling run outside it.

For a typed rejection handler, register the decoder and handler together with
`with_preamble_decoder`. The decoder is synchronous and receives raw buffered
bytes, beginning with an empty slice. Return
`PreambleDecodeStep::NeedMore { additional }` to request bytes,
`Complete { value, consumed }` for success, `Reject(reason)` for a
consumer-defined rejection, or `Malformed(error)` for a bincode decode error.
The framework owns reads, validates `consumed`, and retains bytes beyond that
boundary for application processing. Its read buffer is limited to 1 KiB;
decoder CPU work and allocations beyond that buffer are outside the framework's
bounds.

The paired handler receives `&PreambleRejection<R>` and the mutable stream.
`Rejected(reason)` carries the consumer's enum or other reason; `TimedOut`
identifies the framework deadline; `Io { error, additional }` carries a
transport error or unexpected EOF; `LimitExceeded { decode_error }` identifies
the read-buffer or bincode limit; `Malformed(error)` carries another raw
bincode error; and `InvalidDecoderOutput { consumed, available }` reports an
invalid byte boundary. `reason()` returns the consumer reason when present.
`decode_error()` returns only an original bincode error, when one exists.
Callers can classify each case by variant without parsing strings or inspecting
an embedded I/O error.

Installing a typed decoder pair takes precedence over the legacy failure
callback regardless of registration order. Registering another pair replaces
the previous decoder and handler. Calling `with_preamble::<T>()` clears the
typed pair, the failure callback and any earlier success handler, so register
the success handler again after `with_preamble`. The success handler is
independent of the typed pair and still runs after a successful decode.

Consumer decoder rejections use
`wireframe_preamble_rejections_total{reason="decoder_rejection"}`. Framework
failures use `wireframe_decode_rejections_total` with `path="preamble"` and
fixed `reason` labels: `limit_exceeded` or `decode_error`. Each failure records
only its selected counter. Consumer reason values are not metric labels.
Shutdown can cancel the read or the typed callback, so a reply written by the
callback is best-effort.

Both `PreambleDecodeStep` and `PreambleRejection` are non-exhaustive.
Downstream matches must include a wildcard fallback for future framework
variants.

`PreambleDecodeStep::try_map` maps a `Complete` step. When that step comes from
`decode_bincode_prefix`, it runs after bincode has decoded the whole value; a
custom decoder may complete at a protocol-specific stage. A staged handshake
that must reject an earlier field can inspect that raw prefix in its decoder.
This interim server API does not define the generic setup abstraction described
by RFC 0005.

When decoding fails or times out, an optional failure handler runs before the
connection is closed. The handler is asynchronous and receives both the error
and the mutable `TcpStream`, allowing a response to be written back to the
client.

After a successful decode, an optional success handler runs before the
connection reaches the application. The handler is awaited, so it can complete
a handshake or reject the peer. A success handler that returns an error fails
closed: the error is logged and the connection is closed without invoking
`WireframeApp`, which lets the handler enforce pre-application access controls.
Submit any rejection response before returning the error.

A protocol that may leave framing after the handshake registers
`on_preamble_decode_outcome` instead. The callback writes its handshake reply
through a borrowed write-only view and cannot read, so bytes coalesced with the
preamble stay for the hand-over handler. It returns `PreambleOutcome::Framed`
to enter the application, or `PreambleOutcome::Handover` with a handler that
takes the owned `TcpStream` and its unread bytes, plus an optional separate
teardown. The handler future and its teardown run inside the tracked connection
task, so the connection stays counted and server stop cancels the handler;
`drained()` waits for both to finish. The application's setup and teardown
hooks do not run for a handed-over connection. The two success registration
methods share one slot, and the last one called wins.

<!-- tested-example: configuration-005 -->
```rust,no_run
use futures::FutureExt;
use wireframe::{
    app::WireframeApp,
    server::{PreambleOutcome, WireframeServer},
};

let server = WireframeServer::new(|| -> WireframeApp { WireframeApp::default() })
    .on_preamble_decode_outcome(|_preamble: &(), _stream| {
        async move {
            Ok(PreambleOutcome::handover(|stream, unread| {
                Box::pin(async move {
                    let _ = (stream, unread);
                })
            }))
        }
        .boxed()
    });
```

<!-- tested-example: configuration-004 -->
```rust,no_run
use std::time::Duration;

use futures::FutureExt;
use tokio::io::AsyncWriteExt;
use wireframe::{
    app::WireframeApp,
    serializer::BincodeSerializer,
    server::WireframeServer,
};

let server = WireframeServer::new(|| WireframeApp::<BincodeSerializer>::default())
    .preamble_timeout(Duration::from_secs(2))
    .on_preamble_decode_failure(|_err, stream| {
        async move {
            stream.write_all(b"preamble required").await?;
            Ok(())
        }
        .boxed()
    });
```
