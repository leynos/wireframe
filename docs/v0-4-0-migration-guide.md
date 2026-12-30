# Migration guide: v0.3.0 to v0.4.0

## Who should read this

This guide is for applications moving from Wireframe v0.3.0 to v0.4.0-alpha2.
Most need a handful of small edits. The changes most likely to surprise
application maintainers are the ones that still compile, so read
[Check behaviour that changes silently](#3-check-behaviour-that-changes-silently)
even when the build is already green.

The server type changes and native protocol adapters described below apply to
the development branch after alpha2. Applications pinned to alpha2 keep the
existing server signature and envelope path.

## Upgrading from alpha1

Pin both crates to alpha2. Update handlers, middleware and setup together using
[the connection view](#handlers-take-a-connection-view).
Handle `PushError::QueueFull` during setup. Waiting for the queue to drain
there would prevent setup from completing.

Review exhaustive matches on responses and errors, including ordered
follow-ups. Check assembly limits with empty partial messages as well as full
payloads. Each active assembly consumes capacity. If a fragmented request fails
with `ClientError::PartialWrite`, discard the connection before sending another
request.

## Impact at a glance

Table 1 classifies each change, so inapplicable changes can be skipped.

| Priority              | Area                                           | What to do                                                                               |
| --------------------- | ---------------------------------------------- | ---------------------------------------------------------------------------------------- |
| Required              | Dependencies and Rust 1.95                     | [Update dependencies](#1-update-dependencies)                                            |
| After alpha2 if named | `WireframeServer<F, T, S, Ser, Ctx, E, Codec>` | [Use three type parameters](#wireframeserver-takes-three-type-parameters)                |
| Required if called    | Client `linger`                                | [Delete the calls](#client-linger-is-removed)                                            |
| Required              | Handlers, middleware, and connection setup     | [Take the connection view](#handlers-take-a-connection-view)                             |
| Required if called    | Extractors and `app_data`                      | [Replace them](#removed-extractors-and-app_data)                                         |
| Required if called    | `FragmentationConfig`, `Reassembler`           | [Supply the new limits](#fragment-reassembly-limits)                                     |
| Required if called    | Exhaustive error matches                       | [Add the new arms](#error-enums-gained-variants)                                         |
| Required if called    | Exhaustive `Response` matches                  | [Add the new arm](#response-gained-a-variant)                                            |
| Required if matched   | Exhaustive `Response` follow-up matches        | [Add the composition arm](#response-gained-a-follow-up-variant)                          |
| Required if called    | Protocol errors of `()`                        | [Name the parameter](#the-default-protocol-error-changed)                                |
| Required if called    | `ProtocolHooks` literals                       | [Use `CustomProtocolHooks`](#protocol-hook-ownership-and-dispatch)                       |
| Required if called    | `protocol()`, `protocol_hooks()` return types  | [Name `ErasedProtocolError`](#protocol-errors-may-be-typed)                              |
| Required if called    | `message_assembler()`                          | [Borrow instead of cloning](#application-owned-values-beneath-preparedapp)               |
| Required if called    | `ConnectionContext`, borrowed serializers      | [Adjust construction and bounds](#connection-contexts-and-serializers)                   |
| Required if called    | `wireframe_testing` decode helpers             | [Pass a borrow](#test-decode-helpers-now-borrow)                                         |
| Review if enabled     | `WireframeServer::new`                         | [The factory runs once](#the-application-factory-runs-once)                              |
| Review if enabled     | Server preambles, or none                      | [Deadlines and empty preambles](#preambles-have-a-deadline)                              |
| Review if enabled     | Client preambles                               | [Deadlines and typed rejections](#client-preambles-have-a-deadline-and-typed-rejections) |
| Review if enabled     | Custom parsers, trailing bytes                 | [Decoding is bounded and exact](#decoding-is-bounded-and-exact)                          |
| Review if enabled     | `total_body_len`                               | [Declared lengths are binding](#declared-body-lengths-are-binding)                       |
| Review if enabled     | Per-message limits and metadata                | [Count retained bytes](#the-per-message-size-cap-counts-retained-metadata)               |
| Review if enabled     | Fragmentation with memory budgets              | [Fragments count](#fragments-count-towards-budgets)                                      |
| Review if enabled     | `WireframeProtocol`                            | [All hooks now run](#protocol-hooks-see-handler-responses)                               |
| Review if enabled     | Graceful shutdown, teardown                    | [Connections end differently](#shutdown-and-teardown)                                    |
| Review if enabled     | Push queues and `SessionRegistry`              | [Pushes and sessions](#push-queues-and-sessions)                                         |
| Review if enabled     | Multi-packet correlation                       | [Frames keep their own identifiers](#multi-packet-correlation)                           |
| Review if enabled     | Stream terminators                             | [Omit or match the correlation](#terminators-must-omit-or-match-the-correlation)         |
| Review if enabled     | Client pools                                   | [Client pool behaviour](#client-pool-behaviour)                                          |
| Review if enabled     | Client request hooks                           | [Review the hook chain](#client-request-hooks-are-fallible-and-cover-streaming)          |
| Review if enabled     | Metrics, logs, and exporters                   | [Metrics](#metrics-that-mean-something-new), [dependencies](#dependencies-to-declare)    |
| Recommended           | `WireframeApp::handle_connection`              | [Move off deprecated methods](#4-move-off-deprecated-methods)                            |
| Required if called    | `hotline_codec` or `CodecUnderTest::Hotline`   | [Rename](#hotline-named-codec-and-fixtures-are-now-fixed-header-names)                   |
| Recommended           | Hotline-named codec and fixtures               | [Rename](#hotline-named-codec-and-fixtures-are-now-fixed-header-names)                   |
| Optional              | Streamed requests or replies, pushes, recovery | [Adopt what is new](#5-adopt-what-is-new)                                                |

_Table 1: Obligations when moving from v0.3.0 to v0.4.0._

## 1. Update dependencies

Use Rust 1.95 or newer, which both crates now declare as their minimum. Pin the
exact version during the alpha, and keep the companion test crate in step if
when the companion crate is used:

<!-- tested-example: migration-dependencies -->
```toml
[dependencies]
wireframe = "=0.4.0-alpha2"

[dev-dependencies]
wireframe_testing = "=0.4.0-alpha2"
```

## 2. Fix what the compiler finds

### `WireframeServer` takes three type parameters

`WireframeServer` no longer carries the application's serializer, connection
state, packet and codec types. It is now
`WireframeServer<F, T = (), S = Unbound>`, where `F` is the application factory,
`T` is the preamble type and `S` is the bound or unbound typestate. Remove the
four extra parameters from any type annotation:

<!-- tested-example: migration-server-type-annotation -->
```text
// Before:
// WireframeServer<F, TestPreamble, Unbound, BincodeSerializer, (), Envelope, Codec>
// After:
// WireframeServer<F, TestPreamble, Unbound>
```

`AppFactory` gains an associated `App` type bounded by the sealed
`ServerApplication` trait, and `FactoryResult` gains the same associated type.
Closures returning a `WireframeApp` or a `Result<WireframeApp, E>` are
unchanged and still infer the factory type. When the application type is
otherwise unconstrained, as in
`let _: WireframeServer<_> = WireframeServer::from_app(WireframeApp::default())`,
name the application type first: the server no longer carries the
application's type parameters, so it cannot supply their defaults. Code that
names the factory's associated type directly should use `F::App` or the
concrete application type.

### Client `linger` is removed

`SocketOptions::linger` and `WireframeClientBuilder::linger` are gone, because
duration-based `SO_LINGER` is not safe on Tokio-managed sockets. Delete the
calls, and call `WireframeClient::close().await` for a graceful shutdown.

### Client preamble callbacks and construction

- `ClientPreambleSuccessHandler` and `ClientPreambleFailureHandler` gained a
  stream type parameter. Its `TcpStream` default keeps existing callbacks and
  annotations working. Name the stream type when a callback runs over a
  supplied stream.
- `connect_pool` is now available only on builders whose codec is
  `ClientCodecConfig` and whose stream is `TcpStream`. A custom codec or a
  caller-supplied stream uses `connect` or `connect_with` instead.

### Removed: extractors and `app_data`

`wireframe::extractor`, `AppDataStore`, and `WireframeApp::app_data` are gone.
They were public, but nothing in the runtime called them, so a handler could
never receive what they promised.
[ADR 017](adrs/adr-0017-remove-route-extractors-and-app-data.md) records the
decision. Table 2 says what to use instead.

| Removed                                | Use instead                                                 |
| -------------------------------------- | ----------------------------------------------------------- |
| `FromMessageRequest`, `MessageRequest` | A function that decodes the envelope                        |
| `Payload`                              | `Envelope::payload_bytes`                                   |
| `Message<T>`                           | `T::from_bytes`, or the serializer's decoder                |
| `SharedState<T>`, `app_data`           | An `Arc<T>` captured by the handler                         |
| `ConnectionInfo`                       | `ConnectionView::peer_addr`, in handlers and middleware     |
| `StreamingBody`                        | `streaming_route` and, for `AsyncRead`, `RequestBodyReader` |
| `ExtractError`                         | An application-defined error type                           |

_Table 2: Replacements for the removed items._

Before:

<!-- tested-example: migration-extractors-before -->
```text
let app = WireframeApp::new()?
    .app_data(counter)
    .route(1, handler)?;
```

After:

<!-- tested-example: migration-extractors-after -->
```rust
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use wireframe::app::{Envelope, Handler, WireframeApp};

fn build_app(counter: Arc<AtomicU64>) -> wireframe::Result<WireframeApp> {
    let handler: Handler<Envelope> = Arc::new(move |_: &Envelope, _| {
        let counter = Arc::clone(&counter);
        Box::pin(async move {
            counter.fetch_add(1, Ordering::Relaxed);
        })
    });

    let app: WireframeApp = WireframeApp::new()?.route(1, handler)?;
    Ok(app)
}
```

### Handlers take a connection view

Every handler now receives a `ConnectionView` naming the connection it serves,
and connection setup receives one too.
[ADR 031](adrs/adr-0031-lend-connection-identity-and-state-to-handlers.md)
records the decision. Four signatures change:

- **`route` and `route_response` handlers** take a second argument. Name it `_`
  when it is unused: `|request: &Envelope, _|`.
- **`streaming_route` handlers** take a third: `|parts, body, _|`.
- **`Service::call`** takes `ServiceRequest<'_>`. Add the lifetime wherever a
  `Service` implementation or a middleware function names the request type.
- **`on_connection_setup` callbacks** take one argument, `|_| async { ... }`,
  and the value they return must be `Sync`.

A `from_fn` callback is the exception: it still receives a request it may own
in its future. That request is detached from its connection, so read the view
from `next.connection()`. A callback that forwards with `next.call` borrows the
continuation across the await, so it uses `from_fn_boxed`, whose boxed future
may vary with the continuation's lifetime.

Before:

<!-- tested-example: migration-connection-view-before -->
```text
let handler: Handler<Envelope> = Arc::new(|_: &Envelope| Box::pin(async {}));

let app = WireframeApp::new()?
    .on_connection_setup(|| async { Session::default() })?
    .route(1, handler)?;
```

After:

<!-- tested-example: migration-connection-view-after -->
```rust
use std::sync::Arc;

use wireframe::{
    app::{Envelope, Handler, WireframeApp},
    serializer::BincodeSerializer,
};

#[derive(Default)]
struct Session;

type SessionApp = WireframeApp<BincodeSerializer, Session, Envelope>;

fn build_app() -> wireframe::Result<SessionApp> {
    let handler: Handler<Envelope> = Arc::new(|_: &Envelope, _| Box::pin(async {}));

    let app: WireframeApp = WireframeApp::new()?;
    app.on_connection_setup(|_| async { Session })?.route(1, handler)
}
```

A handler's future now borrows its arguments, which changes two spellings:

- A closure annotated `-> BoxFuture<'static, ()>` no longer matches. Write
  `BoxFuture<'_, ()>`, or remove the annotation.
- A handler written as a named function names the lifetime its future borrows:

<!-- tested-example: migration-connection-view-named-function -->
```rust
use std::{future::Future, pin::Pin, sync::Arc};

use wireframe::app::{ConnectionView, Envelope, Handler};

fn handle<'request>(
    request: &'request Envelope,
    connection: ConnectionView<'request>,
) -> Pin<Box<dyn Future<Output = ()> + Send + 'request>> {
    Box::pin(async move {
        println!("{:?} sent {} bytes", connection.peer_addr(), request.payload_bytes().len());
    })
}

let _handler: Handler<Envelope> = Arc::new(handle);
```

An alias written out by hand, such as
`Arc<dyn Fn(&Envelope) -> BoxFuture<'static, ()> + Send + Sync>`, no longer
names the same type as `Handler<Envelope>`. Use the alias from `wireframe::app`.

### Fragment reassembly limits

`FragmentationConfig` gains `max_concurrent_partials` and `max_buffered_bytes`.
Add both to any struct literal. Use `None` to disable a limit:

<!-- tested-example: migration-fragmentation-config -->
```rust
use std::{num::NonZeroUsize, time::Duration};
use wireframe::fragment::FragmentationConfig;

let config = FragmentationConfig {
    fragment_payload_cap: NonZeroUsize::new(1024).expect("non-zero cap"),
    max_message_size: NonZeroUsize::new(16 * 1024).expect("non-zero cap"),
    max_concurrent_partials: NonZeroUsize::new(64),
    max_buffered_bytes: NonZeroUsize::new(64 * 1024),
    reassembly_timeout: Duration::from_secs(30),
};
assert_eq!(config.max_concurrent_partials.map(NonZeroUsize::get), Some(64));
```

`Reassembler::new` takes the same two limits after its existing arguments. Pass
`None, None` to keep the old unbounded behaviour:

<!-- tested-example: migration-reassembler-new -->
```rust
use std::{num::NonZeroUsize, time::Duration};
use wireframe::fragment::Reassembler;

let message_limit = NonZeroUsize::new(16 * 1024).expect("non-zero cap");
let reassembler = Reassembler::new(
    message_limit,
    Duration::from_secs(30),
    NonZeroUsize::new(64),
    NonZeroUsize::new(64 * 1024),
);
assert_eq!(reassembler.buffered_len(), 0);
```

Applications using `FragmentationConfig::for_frame_budget` or
`enable_fragmentation()` need no edit, but limits now apply. They allow at most
`min(frame_budget, 64)` partial messages, and buffer the larger of
`frame_budget × 64` and `max_message_size` bytes. A connection exceeding either
aggregate cap closes immediately. Per-message size violations are still counted
as deserialization failures.

### Error enums gained variants

Exhaustive matches on these enums will stop compiling. Table 3 lists what to
handle.

| Enum                   | New variants                                                                                             | Add a wildcard arm?          |
| ---------------------- | -------------------------------------------------------------------------------------------------------- | ---------------------------- |
| `ClientError`          | `PoolSaturated { limit }`, `PoolClosed`, `SchedulerFailed`                                               | Yes, now `#[non_exhaustive]` |
| `MessageAssemblyError` | `TooManyConcurrentAssemblies`, `DeclaredTotalTooSmall`, `DeclaredTotalExceeded`, `DeclaredTotalMismatch` | Application-defined          |
| `ReassemblyError`      | `TooManyConcurrentPartials`, `AggregateBufferCapExceeded`                                                | Application-defined          |
| `PushError`            | `RateLimited`, `FrameTooLarge { size, max }`                                                             | Already required             |
| `ServerError`          | `FactoryBuild`, `Prepare`, `AbnormalTermination`                                                         | Already required             |

_Table 3: Error variants added since v0.3.0._

For example, `ClientError` needs a wildcard arm. This is also a good moment to
decide how the application treats a saturated pool, which is temporary and says
nothing about the health of any socket:

<!-- tested-example: migration-client-error-match -->
```rust
use wireframe::client::ClientError;

fn saturation_limit(error: ClientError) -> Option<usize> {
    match error {
        ClientError::PoolSaturated { limit } => Some(limit),
        _ => None,
    }
}
```

And `MessageAssemblyError`, whose new variants all report a protocol violation:

<!-- tested-example: migration-assembly-error-match -->
```rust
use wireframe::message_assembler::MessageAssemblyError;

fn is_retryable(error: MessageAssemblyError) -> bool {
    match error {
        MessageAssemblyError::TooManyConcurrentAssemblies { .. }
        | MessageAssemblyError::DeclaredTotalTooSmall { .. }
        | MessageAssemblyError::DeclaredTotalExceeded { .. }
        | MessageAssemblyError::DeclaredTotalMismatch { .. } => false,
        _ => true,
    }
}
```

### `Response` gained a variant

`Response::CloseAfter { reply, mode }` wraps a reply after which the server
closes the connection. An exhaustive match on `Response` stops compiling. A
consumer that only wants the frames can unwrap the reply and carry on:

<!-- tested-example: migration-response-close-after -->
```rust
use wireframe::response::Response;

fn frame_count(response: Response<u8>) -> Option<usize> {
    match response {
        Response::Single(_) => Some(1),
        Response::Vec(frames) => Some(frames.len()),
        Response::Empty => Some(0),
        Response::CloseAfter { reply, .. } => frame_count(*reply),
        Response::WithFollowUps { reply, .. } => frame_count(*reply),
        Response::Stream(_) | Response::MultiPacket(_) => None,
    }
}

fn main() {
    assert_eq!(frame_count(Response::Vec(vec![1, 2])), Some(2));
}
```

`Response::into_stream` already does this: it yields the reply's frames and
drops the close, because a frame stream has no connection to close.

### `Response` gained a follow-up variant

`Response` gained `WithFollowUps`, so an exhaustive match needs one more arm.
The variant composes a reply with frames written after it, each keeping its own
correlation identifier:

<!-- tested-example: migration-response-follow-up-match -->
```rust
use wireframe::response::Response;

fn is_composed<F, E>(response: &Response<F, E>) -> bool {
    match response {
        Response::WithFollowUps { .. } => true,
        Response::Single(_) | Response::Vec(_) | Response::Stream(_)
        | Response::MultiPacket(_) | Response::Empty | Response::CloseAfter { .. } => false,
    }
}
```

Applications should return the composition unchanged so the connection can
deliver it in order. Code that inspects a response should match the variant it
understands and handle `WithFollowUps` explicitly; splitting the composition is
internal. `Response::with_follow_ups` is the supported way to append the
frames. The [users' guide](users-guide.md#replies-and-their-follow-ups) states
the wire order, and ordinary push-queue order relative to a reply remains
unspecified.

### Purge results now report streaming evictions

`purge_expired` and `purge_expired_at` return `PurgedAssemblies` instead of
`Vec<MessageKey>`. Call `.buffered()` for the keys the previous signature
returned, or `.streaming()` for the streaming identities it reports, including
those an admission-time sweep evicted. A waiting body consumer is told exactly
once. See [ADR 021](adrs/adr-0021-bound-concurrent-message-assemblies.md).

### The default protocol error changed

`WireframeError`, `Response`, `FrameStream`, and `ConnectionActor` used to
default their protocol error parameter to `()`. They now default to
`NoProtocolError`, which lets the default `wireframe::Result<T>` work with
`Box<dyn Error>`. Code that has no protocol errors usually needs no edit. Code
that relied on the old default must now say so:

<!-- tested-example: migration-protocol-error -->
```rust
use wireframe::WireframeError;

let explicit: WireframeError<()> = WireframeError::Protocol(());
assert!(matches!(explicit, WireframeError::Protocol(())));
```

### Protocol hook ownership and dispatch

`ProtocolHooks` was a struct of optional callbacks. It is now an enum of `None`,
`Protocol`, and `Custom`, so that a connection holds one reference to its
protocol. The six callbacks, with the same names, move to
`CustomProtocolHooks`, which also has a seventh, `on_inactivity_expired`. End a
literal with `..CustomProtocolHooks::default()` so that it need not name every
field.

Before:

<!-- tested-example: migration-protocol-hooks-before -->
```text
let hooks = ProtocolHooks {
    before_send: Some(Box::new(|_frame: &mut Vec<u8>, _context| {})),
    ..ProtocolHooks::default()
};
```

After:

<!-- tested-example: migration-protocol-hooks-after -->
```rust
use wireframe::hooks::{CustomProtocolHooks, ProtocolHooks};

let hooks: ProtocolHooks<Vec<u8>, ()> = CustomProtocolHooks {
    before_send: Some(Box::new(|_frame: &mut Vec<u8>, _context| {})),
    ..CustomProtocolHooks::default()
}
.into();
assert!(matches!(hooks, ProtocolHooks::Custom(_)));
```

Code that inspected the fields to detect an installed protocol should match on
`ProtocolHooks::Protocol(_)`. `ProtocolHooks::from_protocol` keeps its
signature, and `on_connection_setup` runs at most once for each hooks value.
`WireframeApp::protocol()` still returns a clone of the application's `Arc`, to
which each live connection adds exactly one further reference.

### Protocol errors may be typed

`WireframeApp::with_protocol` used to require `ProtocolError = ()`. It now
accepts any error type. A handler registered with the new
`route_fallible_response` may raise that type from a streamed reply, and
`handle_error` receives it. `route_response` is unchanged, and still fixes the
error to `()`; `ResponseHandler<E>` is now `ResponseHandler<E, PE>` with `PE`
defaulting to `()`, so existing registrations compile without edits.

The application carries the error as an `ErasedProtocolError`, so `protocol()`
and `protocol_hooks()` on `WireframeApp` and `PreparedApp` name that type where
they named `()`. Code that spells out either return type must follow:

<!-- tested-example: migration-erased-protocol-error -->
```rust
use bytes::Bytes;
use wireframe::{
    app::WireframeApp,
    hooks::{ErasedProtocolError, ProtocolHooks},
};

let app: WireframeApp = WireframeApp::new().expect("builder");
let hooks: ProtocolHooks<Bytes, ErasedProtocolError> = app.protocol_hooks();
assert!(matches!(hooks, ProtocolHooks::None));
```

`protocol()` returns the application's adapter around the installed protocol.
It still dispatches every hook, but its `handle_error` takes the erased value.
See [typed protocol errors](users-guide.md#typed-protocol-errors) and
[ADR 023](adrs/adr-0023-erase-the-protocol-error-at-the-application-builder.md).

### Application-owned values beneath `PreparedApp`

`Arc<PreparedApp>` is the one shared owner for every connection, so the values
beneath it no longer have reference counts of their own. The assembler
accessors on `WireframeApp` and `PreparedApp` now lend a reference:

Before:

<!-- tested-example: migration-message-assembler-before -->
```text
let assembler: Option<Arc<dyn MessageAssembler>> = app.message_assembler().cloned();
```

After:

<!-- tested-example: migration-message-assembler-after -->
```rust
use wireframe::{app::WireframeApp, message_assembler::MessageAssembler};

fn assembler(app: &WireframeApp) -> Option<&dyn MessageAssembler> {
    app.message_assembler()
}
```

If an assembler must outlive the application, keep a separate `Arc`, and
install a small type that forwards to it. Handlers are still shared through the
`Arc` registered. Connections no longer need the serializer to be `Clone`.

### Connection contexts and serializers

- **`ConnectionContext`** is no longer a unit struct, and is
  `#[non_exhaustive]`. Replace literals with `ConnectionContext::default()`.
  Contexts from the server carry `connection_id()`, `peer_addr()`, and the
  accepted preamble through `preamble::<P>()`.
- **Serializers must be `'static`** to handle a connection, whether through
  `PreparedApp` or the deprecated `WireframeApp::handle_connection*` methods,
  so one that borrows local data no longer compiles.
- **`SessionRegistry::insert`** returns a `#[must_use]` `bool`. See
  [Push queues and sessions](#push-queues-and-sessions).

### Test decode helpers now borrow

In `wireframe_testing`, `decode_frames`, `decode_frames_with_max`, and
`decode_frames_with_codec` take `&[u8]` rather than `Vec<u8>`. Pass `&bytes`.

## 3. Check behaviour that changes silently

These changes still compile, so check each one that applies.

### The application factory runs once

`WireframeServer::new` used to call its factory for each connection. It now
calls it once per server run, prepares the result before reporting readiness,
and shares one immutable application across every worker and connection.
Failures surface from the run as `ServerError::FactoryBuild` or
`ServerError::Prepare`.

If the factory created per-connection state, it now creates one shared copy.
Move that state to `on_connection_setup`, and read it in each handler through
the `ConnectionView` the handler receives. A factory that captured a session in
its middleware or route closures becomes a setup hook that builds the session,
and handlers that borrow it:

<!-- tested-example: migration-per-connection-state -->
```rust
use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use wireframe::{
    app::{ConnectionView, Envelope, Handler, ResponseHandler, WireframeApp},
    response::Response,
    serializer::BincodeSerializer,
    server::{ServerError, WireframeServer},
    session::ConnectionId,
};

/// State v0.3.0 code built inside the factory, once per connection.
struct Session {
    connection_id: Option<ConnectionId>,
    peer: Option<SocketAddr>,
    is_online: AtomicBool,
}

type SessionApp = WireframeApp<BincodeSerializer, Session, Envelope>;

/// Mark this connection's session as logged in.
fn login() -> Handler<Envelope> {
    Arc::new(|_request: &Envelope, connection| {
        Box::pin(async move {
            if let Some(session) = connection.state::<Session>() {
                session.is_online.store(true, Ordering::Release);
            }
        })
    })
}

/// Answer only once this connection has logged in.
fn list_users() -> ResponseHandler<Envelope> {
    Arc::new(|_request: &Envelope, connection| {
        Box::pin(async move {
            let is_online = connection
                .state::<Session>()
                .is_some_and(|session| session.is_online.load(Ordering::Acquire));
            if is_online {
                Response::Single(Envelope::new(2, None, b"alice,bob".to_vec()))
            } else {
                Response::Empty
            }
        })
    })
}

/// Runs once per server. It builds no session: none exists yet.
fn build_app() -> wireframe::Result<SessionApp> {
    let app: WireframeApp = WireframeApp::new()?;
    app.route(1, login())?
        .route_response(2, list_users())?
        // Runs once per connection, and is told which connection it is.
        .on_connection_setup(|connection: ConnectionView<'static>| async move {
            Session {
                connection_id: connection.connection_id(),
                peer: connection.peer_addr(),
                is_online: AtomicBool::new(false),
            }
        })?
        .on_connection_teardown(|session: Session| async move {
            println!("{:?} from {:?} left", session.connection_id, session.peer);
        })
}

fn server() -> Result<(), ServerError> {
    let address = "127.0.0.1:0".parse().expect("a valid address");
    let server = WireframeServer::new(build_app).bind(address)?;
    drop(server);
    Ok(())
}

fn main() {
    let runtime = tokio::runtime::Runtime::new().expect("a Tokio runtime");
    let _guard = runtime.enter();
    server().expect("the server binds");
}
```

A factory that collected the decoded preamble for each connection, for example
from a task-local set by the success handler, no longer runs at that point.
Read it where it is needed instead: a protocol hook calls
[`ConnectionContext::preamble`](users-guide.md#using-the-preamble-after-the-handshake),
and connection setup, handlers, and middleware call `preamble::<P>()` on their
`ConnectionView`.

Handlers share the session, so it needs interior mutability for anything they
change, and it must be `Sync`. Teardown still receives it by value, once. The
[users' guide](users-guide.md#reading-connection-state-in-a-handler) covers
streaming handlers and middleware, which read the same view.

If the application is already built, `WireframeServer::from_app` is the clearer
way to say so:

<!-- tested-example: migration-server-from-app -->
```rust
use wireframe::{
    app::WireframeApp,
    server::{ServerError, WireframeServer},
};

fn build_app() -> WireframeApp {
    WireframeApp::default()
}

fn servers() -> Result<(), ServerError> {
    let address = "127.0.0.1:0".parse().expect("a valid address");

    // One-time startup construction through the factory.
    let from_factory = WireframeServer::new(build_app).bind(address)?;

    // Or construct the application before creating the server.
    let from_app = WireframeServer::from_app(build_app()).bind(address)?;

    drop((from_factory, from_app));
    Ok(())
}

fn main() {
    let runtime = tokio::runtime::Runtime::new().expect("a Tokio runtime");
    let _guard = runtime.enter();
    servers().expect("both servers bind");
}
```

### Preambles have a deadline

The server now bounds the preamble read with `DEFAULT_PREAMBLE_TIMEOUT`, which
is 10 seconds. Before, a peer that connected and sent nothing kept a task alive
indefinitely. The deadline covers only the read, not callbacks or message
handling.

A preamble that encodes to no bytes, including the default `()` when no
preamble is configured one, now reads nothing at all. The server used to wait
for a first byte; it now goes straight to the application, which may speak
first. Two kinds of protocol need attention:

- **Slow handshakes.** Set a larger bound with `preamble_timeout`.
- **Server-speaks-first protocols with a preamble.** Disabling the deadline does
  not make the server speak first, because a preamble that has bytes is read
  before anything is written. The greeting must come from a layer that runs
  before the preamble read.

<!-- tested-example: migration-preamble-timeout -->
```rust
use std::time::Duration;

use wireframe::{app::WireframeApp, server::WireframeServer};

fn build_app() -> WireframeApp {
    WireframeApp::default()
}

fn main() {
    let slower_handshake = WireframeServer::new(build_app).preamble_timeout(Duration::from_secs(30));
    let no_deadline = WireframeServer::new(build_app).disable_preamble_timeout();
    drop((slower_handshake, no_deadline));
}
```

The last of the two setters called wins. `Duration::ZERO` clamps to 1 ms, so use
`disable_preamble_timeout()` to remove the deadline, which also brings back
the availability risk it was added to close.

A preamble success callback that returns an error now **closes the
connection**. Before, the error was logged and the connection carried on. Write
any rejection message before returning the error, and do not return `Err` for a
condition considered non-fatal by the application.

### Client preambles have a deadline and typed rejections

The client preamble exchange now defaults to `DEFAULT_PREAMBLE_TIMEOUT`, which
is 10 seconds, the same default as the server. Before, a client with a preamble
and no explicit timeout waited forever for a peer that accepted the connection
and never answered. The setting is stored on the builder, so it applies in
either order relative to `with_preamble`; before, setting `preamble_timeout`
before `with_preamble` silently discarded it. Call `disable_preamble_timeout`
to wait without a bound:

<!-- tested-example: migration-client-preamble-opt-out -->
```rust
use std::time::Duration;

use wireframe::client::WireframeClientBuilder;

// A client that expects a handshake slower than the default deadline.
let slow = WireframeClientBuilder::new()
    .preamble_timeout(Duration::from_secs(30))
    .with_preamble(1_u8);

// A client that must wait without a bound.
let unbounded = WireframeClientBuilder::new()
    .with_preamble(1_u8)
    .disable_preamble_timeout();
let _ = (slow, unbounded);
```

A reply handler may now report a protocol-defined refusal with
`PreambleExchangeError::rejected`. The legacy `on_preamble_success` handler is
unchanged and still reports `ClientError::PreambleRead`. The new
`ClientError::PreambleRejected` variant keeps the protocol error as its source;
`ClientError` is non-exhaustive, so an existing wildcard match compiles
unchanged:

<!-- tested-example: migration-client-preamble-rejection -->
```rust
use futures::FutureExt;
use wireframe::client::{PreambleExchangeError, WireframeClientBuilder};

let builder = WireframeClientBuilder::new()
    .with_preamble(1_u8)
    .on_preamble_reply(|_preamble, _stream| {
        async move { Err::<Vec<u8>, _>(PreambleExchangeError::rejected("status 3")) }.boxed()
    });
let _ = builder;
```

Socket write and flush failures during the preamble now surface as
`ClientError::PreambleWrite` rather than `ClientError::PreambleEncode`. Match
the transport failure separately from an encoding failure:

<!-- tested-example: migration-client-preamble-write -->
```rust
use wireframe::client::ClientError;

fn is_write_failure(error: &ClientError) -> bool {
    matches!(error, ClientError::PreambleWrite(_))
}

fn is_encode_failure(error: &ClientError) -> bool {
    matches!(error, ClientError::PreambleEncode(_))
}

let _ = (is_write_failure, is_encode_failure);
```

The unit preamble remains the route for text and server-first greetings:
`with_preamble(())` with an `on_preamble_reply` handler that performs the
greeting I/O and returns leftover bytes. The
[users' guide](users-guide.md#text-and-server-first-greetings) shows the
delimiter buffering and size limit that route needs.

### Decoding is bounded and exact

The bundled bincode decoders now limit the work a peer can demand with a
declared container length. `Message::from_bytes`, `BincodeSerializer`,
reassembled messages, and the Serde bridge share a 16 MiB budget
(`MAX_FRAME_LENGTH`), and preamble decoding has its own 1 KiB budget. Custom
decoders and resource needs specific to application types still need their own
validation.

An inbound `Envelope` frame must now contain exactly one value, so **trailing
bytes are a decoding error**. If a producer appended data after an envelope,
move that data inside the envelope or send another frame. The same rule binds
custom serializers: a `FrameMetadata::parse` implementation that skips full
deserialization, or a custom `deserialize`, must report consuming the whole
frame.

Lower-level APIs keep their prefix behaviour: `Message::from_bytes` still
returns the bytes consumed, and `read_preamble` still returns leftovers. The new
`wireframe_decode_rejections_total` counter shows what is being rejected.

### Declared body lengths are binding

`FirstFrameHeader::total_body_len` was a hint. It is now a commitment to the
exact body length. A mismatch counts as a deserialization failure. On buffered
routes, rejection happens before dispatch. A declaration failure on a live
streaming continuation terminates the body after earlier chunks may have
reached the handler. The runtime logs a terminal error whose delivery times out
or finds the receiver gone.

Set the field to `None` to opt out of the equality requirement when the
protocol supplies advisory totals. The per-message cap still applies. See
[ADR 015](adrs/adr-0015-declared-total-body-length-is-authoritative.md) for the
decision.

### The per-message size cap counts retained metadata

Measure a logical message as its first-frame metadata plus its accumulated
body. Previously, buffered continuations counted only body bytes. A message
that passed the first-frame check could therefore grow past the cap as later
frames arrived. Such a continuation now reports `MessageTooLarge`. See
[ADR 002](adrs/adr-0002-streaming-requests-and-shared-message-assembly.md).

The effective limit is the smaller of the fragmentation `max_message_size` and
`bytes_per_message`. Check both when raising the limit. To keep the current
limit, reduce the total body size or the metadata block. Changing frame sizes
leaves the total unchanged.

`MessageTooLarge::attempted` now reports the metadata-inclusive total. A sum
that overflows `usize` is rejected even when the configured limit is
`usize::MAX`. On the first frame, the cap uses the larger of the actual body
length and the declaration. Declaration errors still take precedence there. On
a continuation that exceeds both the cap and the declared total,
`MessageTooLarge` takes precedence over `DeclaredTotalExceeded`.

For a live streaming body, a rejected continuation terminates the stream. The
handler may have received or consumed earlier chunks, and delivery of the
terminal error can time out or find the receiver gone. When another body owns
the streaming slot, the connection assembles the message as a buffered one. A
cap violation in that case can reject it before its handler starts. Streaming
continuations already counted metadata. The change to live streaming admission
concerns the first-frame check and overflow handling.

### Message assembly caps and charges partials

`MessageAssemblyState` now caps how many assemblies may be in flight and
charges each buffered partial a fixed `MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES`
(64 bytes) against the aggregate budgets. An empty buffered assembly therefore
still consumes budget, and a frame that exactly filled a budget in an earlier
release may now exceed it. `total_buffered_bytes` still reports exact payload
bytes; `total_charged_bytes` reports the budget figure, and admission and
memory-pressure decisions use it. Aggregate-budget errors report charged
`attempted` values.

Streaming partials are excluded from the entry charge, but their body chunks
remain subject to the aggregate byte budgets through the connection queue, and
single-frame messages bypass the assembly budget check. The cap counts buffered
and streaming partials together, and the server path defaults to 64 concurrent
assemblies per connection. Raise or lower it on the builder;
`NonZeroUsize::MAX` is effectively unbounded:

<!-- tested-example: migration-max-concurrent-assemblies -->
```rust
use std::num::NonZeroUsize;

use wireframe::{app::WireframeApp, serializer::BincodeSerializer};

let cap = NonZeroUsize::new(16).expect("non-zero");
let _app = WireframeApp::<BincodeSerializer>::new()
    .expect("builder")
    .max_concurrent_assemblies(cap);
```

A directly constructed `MessageAssemblyState::new` or `with_budgets` remains
uncapped, preserving its previous behaviour, unless
`with_max_concurrent_assemblies` is called:

<!-- tested-example: migration-state-max-concurrent-assemblies -->
```rust
use std::{num::NonZeroUsize, time::Duration};

use wireframe::message_assembler::MessageAssemblyState;

let state = MessageAssemblyState::new(
    NonZeroUsize::new(1024).expect("message size must be non-zero"),
    Duration::from_secs(30),
)
.with_max_concurrent_assemblies(Some(NonZeroUsize::new(16).expect("cap must be non-zero")));
let _ = state;
```

A first frame beyond the cap fails with
`MessageAssemblyError::TooManyConcurrentAssemblies`, which carries the key, the
attempted count, and the limit, and is reported through the inbound
deserialization-failure policy. See
[ADR 021](adrs/adr-0021-bound-concurrent-message-assemblies.md).

### Message assembly limits no longer need an inflated frame length

The largest assembled message and the assembly expiry used to follow the
fragmentation configuration or, with fragmentation off, the codec's
`max_frame_length`: sixteen frames and thirty seconds. Those derived values are
unchanged, so no application has to act. An application that reported its
logical message size as `max_frame_length`, or enabled fragmentation only to
reach these limits, can now state them directly and restore the true frame
length:

<!-- tested-example: migration-message-assembly-config -->
```rust
use std::{num::NonZeroUsize, time::Duration};

use wireframe::{
    app::{MessageAssemblyConfig, WireframeApp},
    serializer::BincodeSerializer,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cap = NonZeroUsize::new(1024 * 1024).ok_or("the size cap must be non-zero")?;
    let config = MessageAssemblyConfig::new()
        .with_max_message_size(cap)
        .with_expiry(Duration::from_secs(5));
    let _app = WireframeApp::<BincodeSerializer>::new()?
        .buffer_capacity(32 * 1024)
        .message_assembly(config);
    Ok(())
}
```

Without a `memory_budgets` call, the derived budgets grow to admit the cap.
Explicit budgets apply as written, and the smaller of the cap and
`bytes_per_message` is the per-message limit. An expiry set with `with_expiry`
is clamped between 1 ms and 24 hours and cannot be disabled; one inherited from
a fragmentation `reassembly_timeout` is used as written, as before. The limits
apply once a `MessageAssembler` is installed. Expired assemblies are counted by
the new `wireframe_message_assemblies_expired_total` metric, which a directly
constructed `MessageAssemblyState` also records. See
[ADR 026](adrs/adr-0026-configure-message-assembly-independently-of-fragmentation.md).

### Fragments count towards budgets

Bytes retained by fragment reassembly now count towards memory-budget read
pacing and hard-cap aborts, even with message assembly disabled. A workload
that fragments heavily may start pacing or closing where it did not before, so
review `memory_budgets` values under realistic load.

### Protocol hooks see handler responses

Server connections now run every `WireframeProtocol` hook. `before_send` used
to run only for push and multi-packet frames. It now runs exactly once for
every outbound frame, including each fragment of a fragmented reply, after the
frame is serialized and wrapped and before it is encoded:

<!-- tested-example: migration-before-send-order -->
```text
serialize -> FrameCodec::wrap_payload -> before_send -> codec encode -> socket
```

Hooks that mark or edit frames, it now affects ordinary replies as well. Its
output must stay within the codec's `max_frame_length`. The default codec
rejects an oversized frame, which fails the send, while a custom encoder must
enforce the limit itself. The direct helpers `send_response`,
`send_response_framed`, and `send_response_framed_with_codec` still bypass the
hook.

The other hooks now fire too, so remove any code that previously stood in for
them:

- **`on_connection_setup`** runs once, before the first frame is read, with a
  handle for pushing frames to that connection.
- **`on_command_end`** runs after each completed reply, including an ordinary
  `route` reply. It is not a cleanup guarantee: a cancelled reply skips it, as
  does one whose terminator could not be written.
- **`handle_error`** receives a protocol error from a streamed reply. The
  connection then closes. A malformed frame does not reach it. The error
  [may be typed](#protocol-errors-may-be-typed).
- **`on_eof`** runs when a peer vanishes part-way through a frame, and not after
  a clean close. A custom codec must return `CodecError::Eof` with
  `EofError::MidHeader` or `EofError::MidFrame` from `decode_eof` to take part.

The [users' guide](users-guide.md#protocol-hooks) has the whole contract.

### Shutdown and teardown

- **Shutdown ends idle connections.** It used to wait for every peer to
  disconnect. A connection waiting for input now closes when the server stops.
  Pending work can be abandoned on shutdown. A streamed reply continues while
  it makes progress, and a write that would block is abandoned.
- **The listener closes at the end of the accept loops.** The address can
  refuse new connections while existing tasks are still draining. Use
  `ServerShutdown::drained().await` to observe completion of the tracked tasks
  as well as release of the listener. See
  [ADR 014](adrs/adr-0014-server-shutdown-ownership-and-terminal-observation.md).
- **Teardown runs after errors and handler panics.** A stream-processing error
  used to skip it. It now runs exactly once, after the transport is released,
  for every ending the connection task survives. A handler panic is raised
  again once teardown succeeds, so it is still logged and counted.
- **Teardown has limits.** It does not run if setup was absent, failed, or never
  finished, or if the connection future is dropped or aborted first. Stopping
  the server is not one of those: the connection ends and teardown runs. A
  teardown that panics is not retried, and `panic = "abort"` builds neither
  recover a handler panic nor run destructors.

### Push queues and sessions

Server connections now have push queues, and register themselves with the
application's `SessionRegistry`.

- **Identifiers come from the registry.** They start at 1 and are never reused.
  Address a connection by the one it publishes, by the identifier it publishes.
- **`insert` refuses to replace a live entry**, and returns `false`. Call
  `remove` first to replace an entry, or keep separate entries in a separate
  registry.
- **`try_push` obeys the rate limit.** It used to bypass it, and now returns
  `PushError::RateLimited` when there is room but no permit.
- **The awaited pushes reserve capacity first**, and then wait for a permit. The
  order used to be the other way round.
- **Setup holds the queues.** Until `on_connection_setup` returns, nothing
  drains a connection's push lanes. A push within capacity is accepted and
  delivered once the connection starts. An awaited push that finds a lane full
  returns `PushError::QueueFull` at once, rather than waiting for a drain that
  cannot start until setup returns; the same applies to every other producer
  that addresses the published connection. Once setup returns, a full lane is
  ordinary back-pressure again. See
  [Setup and teardown](users-guide.md#setup-and-teardown).
- **An unusable push-queue template ends the connection before setup.**
  Preparation already rejects one with `PrepareError::InvalidPushConfig`; a
  template that still fails when the connection is published is a defensive
  backstop. That connection ends before setup, so neither setup nor teardown
  runs.
- **`with_codec` clears the queue template and registry**, as it does the
  protocol.

### Decoder failures

With no recovery hook installed, a decoder failure still closes the connection.
Each failure now increments `wireframe_codec_errors_total`. To choose a policy,
see [Codec recovery policies](users-guide.md#codec-recovery-policies).

### Multi-packet correlation

When a request carries no correlation identifier, a multi-packet frame that
supplies its own now keeps it, rather than having it cleared. A frame that
differs from the request's identifier is still overwritten, with a warning. On
a server connection, a terminator keeps whatever identifier `stream_end_frame`
gave it.

### Terminators must omit or match the correlation

`ResponseStream` used to accept any frame that `Packet::is_stream_terminator`
matched, whatever its correlation identifier. A terminator stamped for another
request could therefore end this stream successfully, which made a truncation
indistinguishable from normal completion. The client now accepts only a
terminator that carries no identifier or the request's own. Anything else ends
the stream with `ClientError::StreamCorrelationMismatch`.

Any protocol that can emit a terminator whose identifier names another request
is affected, whether that identifier is fixed or derived. Return `None` for the
identifier instead, which remains the compatibility form and is what
`stream_end_frame` can produce on a prepared server connection: the adapter
writes the protocol's frame unchanged, and `stream_end_frame` receives a
`ConnectionContext` that carries no request correlation.

### Client pool behaviour

- **Waiters are capped.** At most `max_waiters` acquisitions may queue, 64 by
  default. Further attempts return `ClientError::PoolSaturated { limit }` at
  once. Raise it with `ClientPoolConfig::max_waiters` for bursty callers.
- **Closed pools report it.** Acquiring from a closed pool used to return a
  recyclable I/O disconnection, and now returns `ClientError::PoolClosed`. A
  scheduler that died abnormally returns `ClientError::SchedulerFailed`.
  Neither means a socket is dirty, so discard the pool and reconnect instead of
  retrying.
- **`close()` waits longer.** It now returns once every queued acquisition has
  been resolved and the scheduler task has finished.
- **Interrupted work discards the socket.** A socket is no longer reused after a
  cancelled operation or an unread split-phase reply, so a late response cannot
  reach the next caller. Finish `send` and `receive` on the same lease to keep
  the socket warm. `wireframe_pool_connection_discards_total` counts these.

<!-- tested-example: migration-pool-closed -->
```rust,no_run
use wireframe::client::{ClientError, ClientPoolConfig, WireframeClient};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let address = "127.0.0.1:7878".parse()?;
    let pool = WireframeClient::builder()
        .connect_pool(address, ClientPoolConfig::default().max_waiters(128))
        .await?;
    let mut handle = pool.handle();
    pool.close().await;

    let refused = handle.acquire().await;
    assert!(matches!(refused, Err(ClientError::PoolClosed)));
    Ok(())
}
```

### Client request hooks are fallible and cover streaming

Existing `before_send` and `after_receive` closures still compile unchanged,
but the hook chain around them grew in three ways that can change behaviour
silently:

- **`send_streaming` now runs the outbound chain for every chunk.** Each chunk
  was previously written straight to the transport. A hook that counts or
  rewrites frames now sees streamed bodies, including a frame's protocol
  header. A hook that enlarges a chunk is not clamped; keep the result within
  the codec's maximum frame length.
- **Hooks can reject a frame.** `try_before_send` and `try_after_receive`
  receive an opaque context and return `ClientHookError`. A rejection becomes
  `ClientError::HookRejected { origin, source }`, and the error hook runs once
  before the caller sees it. The connection must not be reused afterwards,
  because an earlier hook may have changed state the peer has not seen; a
  pooled client recycles the socket, while a direct client's caller must close
  and reconnect. Only a fresh connection reruns `on_connection_setup`. State
  captured in a hook closure is shared across reconnections and is not reset,
  so hooks that keep protocol state must move it into the connection state.
  Validating before mutating or rolling back on `Err` only prevents a
  speculative mutation; neither resynchronizes captured state with a
  replacement connection.
- **Hooks can read setup state.** The context's `state()` and `state_mut()`
  borrow the value returned by `on_connection_setup`. Registering a setup
  handler changes the state type: legacy hooks survive in order, while
  contextual hooks typed on the previous state are dropped.

Before, an inbound transform could only rewrite bytes and hope deserialization
failed:

<!-- tested-example: migration-client-hooks-before -->
```rust,no_run
use wireframe::client::WireframeClientBuilder;

let builder = WireframeClientBuilder::new().after_receive(|bytes: &mut bytes::BytesMut| {
    if bytes.first() != Some(&0x7f) {
        // The hook cannot reject the frame, so corrupt it and hope decoding fails.
        bytes.clear();
    }
});
let _ = builder;
```

After, the same check rejects the frame with a typed error and can consult
per-connection state:

<!-- tested-example: migration-client-hooks-after -->
```rust,no_run
use wireframe::client::{ClientHookError, WireframeClientBuilder};

let builder = WireframeClientBuilder::new()
    .on_connection_setup(|| async { 0_usize })
    .try_after_receive(|ctx| {
        if ctx.payload().first() != Some(&0x7f) {
            return Err(ClientHookError::new("bad frame marker"));
        }
        if let Some(requests) = ctx.state_mut() {
            *requests += 1;
        }
        Ok(())
    });
let _ = builder;
```

A `ResponseStream` now yields a terminal decode, correlation, I/O, or hook
error only after its error-hook notification completes. Dropping the stream
before then cancels the notification, and a `typed_with` mapper error does not
run the error hook.

### Metrics that mean something new

- **`wireframe_connections_active`** counts accepted connections, from `accept`
  until the connection task ends.
- **`wireframe_codec_errors_total`** is recorded by the server. An oversized
  frame has the `error_type` of `framing`, so an alert on `io` must match that
  too.

### Dependencies to declare

Wireframe no longer brings these along at run time. Declare them directly when
feature unification previously provided them indirectly:

- **`metrics-exporter-prometheus`** is now only a development dependency.
- **`tracing-subscriber`** was never a part of Wireframe's API, and is now only
  a development dependency. Wireframe has no subscriber of its own, and an
  application that installs one keeps working.

<!-- tested-example: migration-observability-dependencies -->
```toml
[dependencies]
metrics-exporter-prometheus = "0.18"
tracing-subscriber = { version = "0.3", features = ["env-filter"] }
```

See [Observability](users-guide.md#observability) for how to install them.

### Smaller changes

- Dead-letter queue warnings no longer include frame contents, which matters if
  logs are scraped.
- Dead-letter queue warnings now carry `dropped_lower_bound=` after
  `dropped=`. It is `false` for ordinary counts; `true` means the pending count
  saturated at `usize::MAX`, so `dropped=` is a lower bound. Parsers that split
  on `dropped=` are unaffected.
- `SendError`'s message now begins `serialization error:`, not
  `serialisation error:`. The prefixes are a stable contract from this release.
- Dropping a `run_with_shutdown` future now cancels the accept loops and
  releases the listener, so keep the future alive for as long as the server
  should run.
- `WireframeClient`, `WireframeClientBuilder`, and `ResponseStream` gained a
  trailing frame codec type parameter that defaults to `ClientCodecConfig`.
  Annotations that omit it keep their meaning. The `Debug` output of
  `WireframeClient` now reports `max_frame_length` instead of the whole
  `ClientCodecConfig`.
- A length prefix wider than `usize` now saturates at `usize::MAX` and is
  reported as an oversized frame, rather than being rejected as a decode error.
  The classification affects only platforms whose `usize` is narrower than the
  configured prefix.

## 4. Move off deprecated methods

`WireframeApp::handle_connection` and `WireframeApp::handle_connection_result`
are deprecated, which fails builds using `-D warnings`. They rebuild the
middleware chain for every connection. Applications that accept streams
directly should prepare the application once and reuse the result:

<!-- tested-example: migration-prepared-app -->
```rust
use tokio::io::duplex;
use wireframe::app::{PreparedApp, WireframeApp};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Register every route and middleware first: `prepare` consumes the builder.
    let prepared: PreparedApp = WireframeApp::new()?.prepare().await?;

    let (client_one, server_one) = duplex(64);
    drop(client_one);
    prepared.handle_connection_result(server_one).await?;

    let (client_two, server_two) = duplex(64);
    drop(client_two);
    prepared.handle_connection_result(server_two).await?;
    Ok(())
}
```

`prepare` returns `Result<PreparedApp, PrepareError>`. It fails with
`PrepareError::InvalidPushConfig` if a push-queue template has an unusable
capacity or rate. `PreparedApp::handle_connection` is the variant that logs
errors rather than returning them.

The `wireframe_testing` builder drivers such as `drive_with_frames` carry no
deprecation warning, but they use the deprecated path internally. Tests that
want to prove one-time middleware preparation should move to the prepared
drivers:

<!-- tested-example: migration-prepared-test-drivers -->
```rust
use wireframe::app::WireframeApp;
use wireframe_testing::{drive_prepared_with_frames, prepare_and_drive_with_frames};

async fn drive() -> Result<(), Box<dyn std::error::Error>> {
    let app: WireframeApp = WireframeApp::new()?;
    let _once = prepare_and_drive_with_frames(app, Vec::new()).await?;

    let app: WireframeApp = WireframeApp::new()?;
    let prepared = app.prepare().await?;
    let _reused = drive_prepared_with_frames(&prepared, Vec::new()).await?;
    Ok(())
}
```

`WireframeApp::with_push_dlq` is deprecated too. Its sink received serialized
payloads, and nothing is sent to it now, which a warning says when it is
configured. Put a `dlq` sender on the template passed to `with_push_queues`,
and dropped frames arrive as codec frames.

### Hotline-named codec and fixtures are now fixed-header names

The example codec never implemented the Hotline transaction header: its field
order, field meaning and size words differ, so the two formats are not
interoperable and Hotline bytes can be misinterpreted. The codec, its example
target, its Criterion labels and the `wireframe_testing` fixtures now use
neutral fixed-header names. The valid byte layout is unchanged. The decoder now
rejects a payload length the header's `u32` frame-length field cannot represent
with `payload too large` before the size-consistency check, which also keeps
the length arithmetic overflow-free on 32-bit targets.

Table 4 maps the old names to their replacements. The old Rust names remain as
deprecated aliases until a later breaking release, so existing code still
compiles but warns; builds using `-D warnings` fail until the names are
updated. The `hotline_codec` example target and `CodecUnderTest::Hotline` are
removed rather than aliased.

| Old                               | New                              |
| --------------------------------- | -------------------------------- |
| `HotlineFrame`                    | `FixedHeaderFrame`               |
| `HotlineFrameCodec`               | `FixedHeaderFrameCodec`          |
| `HotlineAdapter`                  | `FixedHeaderAdapter`             |
| `valid_hotline_wire`              | `valid_fixed_header_wire`        |
| `valid_hotline_frame`             | `valid_fixed_header_frame`       |
| `oversized_hotline_wire`          | `oversized_fixed_header_wire`    |
| `truncated_hotline_header`        | `truncated_fixed_header`         |
| `truncated_hotline_payload`       | `truncated_fixed_header_payload` |
| `correlated_hotline_wire`         | `correlated_fixed_header_wire`   |
| `sequential_hotline_wire`         | `sequential_fixed_header_wire`   |
| `mismatched_total_size_wire`      | unchanged                        |
| `hotline_codec` target            | `fixed_header_codec`             |
| `CodecUnderTest::Hotline`         | `CodecUnderTest::FixedHeader`    |
| Criterion `hotline_*` identifiers | `fixed_header_*`                 |
| Criterion `*_hotline_*` segments  | `*_fixed_header_*`               |

_Table 4: Fixed-header renames in v0.4.0._

Pipeline identifiers embed the codec segment after the stage prefix:
`middleware_passthrough_hotline_large_readonly` becomes
`middleware_passthrough_fixed_header_large_readonly`, and the `hook_mutation_*`
and `outbound_*` rows follow the same substitution.

Run the renamed example with:

<!-- tested-example: migration-fixed-header-example -->
```bash
cargo run --example fixed_header_codec --features examples
```

Saved Criterion baselines record `hotline_*` identifiers and `*_hotline_*`
stage segments. They measured the workload now labelled `fixed_header_*`;
re-measure rather than comparing new runs against the old identifiers.

## 5. Adopt what is new

These features are opt-in:

- **`WireframeApp::streaming_route`** delivers a request body in chunks. Use it
  to process an upload incrementally. See
  [Receiving an upload](#receiving-an-upload).
- **`WireframeApp::route_response`** lets a handler return a reply of one frame,
  several, or a stream. See
  [Response-producing routes](users-guide.md#response-producing-routes).
- **`WireframeApp::fallback`** answers buffered messages whose identifier has
  no registered route. It is opt-in, it does not run `wrap` middleware, and it
  is application-wide. See
  [Fallback handlers](users-guide.md#fallback-handlers).
- **`with_push_queues` and `with_session_registry`** let a server send frames
  nobody asked for. See
  [Server connections and push queues](users-guide.md#server-connections-and-push-queues).
- **`WireframeApp::inactivity`** closes a connection that completes no message
  for a configured period, and `on_inactivity_expired` lets a protocol send a
  frame, wait again, or stay open instead. See
  [Closing idle connections](users-guide.md#closing-idle-connections).
- **`with_recovery_hook` and `recovery_config`** decide what a decoder failure
  does. See [Codec recovery policies](users-guide.md#codec-recovery-policies).
- **`WireframeServer::with_preamble_decoder` and its `PreambleRejection`
  handler** let a server choose a reply from a typed preamble rejection reason.
  See
  [Select a reply with a typed rejection reason](users-guide.md#select-a-reply-with-a-typed-rejection-reason).
- **`WireframeClientBuilder::with_codec`** frames a client with the same
  `FrameCodec` the server installs, so a protocol with its own framing no
  longer needs a handwritten client. See
  [Framing with the server's codec](users-guide.md#framing-with-the-servers-codec).
- **`WireframeClientBuilder::for_stream` and `connect_with`** run the framed
  client over a caller-supplied transport. See
  [Running the client over a supplied transport](users-guide.md#running-the-client-over-a-supplied-transport).
- **`WireframeClient::into_transport`** returns the stream together with the
  bytes the framing layer read but did not consume, so another protocol phase
  can continue at the exact boundary.
- **`WireframeServer::on_preamble_decode_outcome` and
  `PreambleOutcome::Handover`** let a setup outcome hand the owned connection
  and its unread bytes to application code that never enters `WireframeApp`. See
  [Handing a connection to a raw phase](users-guide.md#handing-a-connection-to-a-raw-phase).
- **`FrameCodec::into_payload_buffer`** hands a received payload to the client
  as a mutable buffer. The default copies, so existing codecs need no change.
  See [Zero-copy payloads](users-guide.md#zero-copy-payloads).
- **`FrameCodec::max_payload_length`** tells the client how large a
  `send_streaming` chunk may be. It defaults to `max_frame_length`; override it
  if the encoder accepts less, because it counts bytes the codec adds against
  its limit or because the length field cannot declare the configured limit.
- **`WireframeServer::spawn`** runs the server in the background and returns a
  cloneable `ServerShutdown` with `stop()` and `drained()`. See
  [Running servers](users-guide.md#running-servers).
- **`PushHandle::close`, `SessionRegistry::close`, and
  `Response::close_after`** close a connection from the server's side,
  gracefully or immediately. **`ServerShutdown::stop_with_drain`** requests a
  graceful close for every connection, and **`ServerShutdown::stop`** stops the
  server immediately. See
  [Closing a connection](users-guide.md#closing-a-connection) and
  [Shutting down](users-guide.md#shutting-down).
- **`wireframe_testing::spawn_wireframe_server`** starts a real test server
  under the protocol configuration. See
  [the lifecycle harness](#start-a-test-server-with-the-lifecycle-harness).
- **`wireframe_testing::spawn_wireframe_server_and_connect`** composes a ready
  server with a caller-supplied asynchronous connector that speaks any
  protocol. See
  [A caller-supplied connector](users-guide.md#a-caller-supplied-connector).
- **`benchmark_alloc_support`** in `wireframe_testing` measures allocations. See
  [Counting allocations](users-guide.md#counting-allocations).
- **`drive_with_frame_with_capacity_mut` and
  `drive_with_frames_with_capacity_mut`** are now exported from the
  `wireframe_testing` crate root. See
  [Testing a protocol](users-guide.md#testing-your-protocol).
- **More `const fn`s** across configuration. See
  [Compile-time configuration](users-guide.md#compile-time-configuration).
- **`wireframe::client::multiplex`** opens several correlated requests on one
  connection with protocol-native frame-header keys. See
  [Native correlation and multiplexed sessions](users-guide.md#native-correlation-and-multiplexed-sessions).

- **`WireframeClient::call_correlated_routed` and `call_streaming_routed`**
  accept a caller-owned `UnsolicitedRouter` and route frames the classifier
  does not claim to a bounded sink. They are opt-in; `call`, `call_correlated`,
  `call_streaming`, and `receive_streaming` keep their behaviour. See
  [Receiving server pushes on the client](users-guide.md#receiving-server-pushes-on-the-client).

### Native protocol adapters

`wireframe::adapter` is new and optional. It hosts protocols whose frames are
not envelopes through `NativeApp`, `NativeFraming`, `NativeAdapter` and
`NativeHandler`, on the same `WireframeServer` and connection lifecycle as the
envelope path. Envelope-based applications need no change. The interim driver
is serial: it has no read timeout, inactivity deadline, push queue or
concurrent operations. See
[Native protocol adapters](users-guide.md#native-protocol-adapters).

### Receiving an upload

`StreamingBody` was an extractor and never ran inside a route. Register the
message ID with `streaming_route` to receive `RequestParts` and a
`RequestBodyStream` from the runtime. A `RequestBodyReader` adapts the stream
when an existing parser takes `AsyncRead`. The example uses `futures = "0.3"`
as a direct dependency for `StreamExt`.

<!-- tested-example: migration-streaming-request-route -->
```rust
use std::sync::Arc;

use futures::StreamExt;
use wireframe::app::{StreamingHandler, WireframeApp};

const UPLOAD: u32 = 42;

fn main() -> wireframe::Result<()> {
    let receive: StreamingHandler = Arc::new(|_parts, mut body, _| {
        Box::pin(async move {
            while let Some(Ok(_chunk)) = body.next().await {
                // Process each chunk as it arrives.
            }
            None
        })
    });
    let _app: WireframeApp = WireframeApp::new()?.streaming_route(UPLOAD, receive)?;
    Ok(())
}
```

Streaming routes bypass the middleware chain. Keep authentication and other
required checks in the handler when migrating a route that relied on
middleware. See
[streaming request body consumption](users-guide.md#streaming-request-body-consumption)
for error handling, replies and back-pressure.

### Start a test server with the lifecycle harness

For a real loopback server under a custom protocol configuration, pass a
configured, unbound `WireframeServer` to `spawn_wireframe_server`. It waits
until the server is ready and returns a handle with the bound address. Keep
using `spawn_wireframe_pair` when the default test client is also needed. When
the test must speak a protocol of its own, `spawn_wireframe_server_and_connect`
passes the ready address to a caller-supplied asynchronous connector and
returns the running handle with that connector's client.

<!-- tested-example: migration-server-lifecycle-harness -->
```rust,no_run
use wireframe::{app::WireframeApp, server::WireframeServer};
use wireframe_testing::{TestResult, spawn_wireframe_server};

async fn example() -> TestResult<()> {
    let server =
        WireframeServer::new(|| -> WireframeApp { WireframeApp::default() })
            .workers(1);
    let mut running = spawn_wireframe_server(server).await?;
    assert!(running.local_addr().ip().is_loopback());
    running.shutdown().await?;
    Ok(())
}
```

Leave `ready_signal` unset because the helper installs its own sender. Dropping
the handle asks the server to stop. Call `shutdown().await` to wait for the
drain, and use `shutdown_outcome()` to inspect the recorded result.
`ServerHarnessOptions` controls the bounds for readiness and shutdown. See the
[server lifecycle harness](wireframe-testing-crate.md#protocol-agnostic-server-lifecycle-harness).

### Copied-byte counters

`wireframe::benchmark_counters` is new since v0.3.0, so this concerns only
applications that used development builds. `CopiedBytes` gained a
`deserialized` field, for the copy made when an inbound frame becomes an
envelope, and `record_deserialized` records it. A literal that names every
field must add it:

Before:

<!-- tested-example: migration-copied-bytes-before -->
```text
let copied = CopiedBytes {
    serialized: 0,
    handoff: 0,
    framed: 0,
};
```

After:

<!-- tested-example: migration-copied-bytes-after -->
```rust
use wireframe::benchmark_counters::CopiedBytes;

let copied = CopiedBytes {
    serialized: 0,
    handoff: 0,
    framed: 0,
    deserialized: 0,
};
assert_eq!(copied.total(), 0);
```

## What does not need to change

- **Route handlers.** The `Handler<E>` signature, `route`, and its default echo
  reply are unchanged.
- **Middleware.** `Transform`, `Service`, and `wrap` are unchanged.
- **Memory budgets and fragmentation wire format.** Values and bytes keep their
  meaning, aside from the limits described above.

The zero-copy byte migration is **not** part of this release either, so there
is nothing to do for it yet:

- `Serializer::serialize` still returns `Vec<u8>`.
- There is no `PayloadBytes` type or `serialize_to_vec` method. Earlier drafts
  of this guide described them, in error.
- Middleware and hooks keep using `frame_mut()`, `into_inner()`, and `Vec<u8>`.

`FrameCodec` already offers an optional optimization, unchanged since v0.3.0:
store payloads as `Bytes` and override `frame_payload_bytes` to return a cheap
clone. The [users' guide](users-guide.md#zero-copy-payloads) shows how. The
[zero-copy migration roadmap](zero-copy-frame-and-payload-migration-roadmap.md)
tracks the staged plan.

## Migration checklist

- [ ] Build with Rust 1.95 or newer, and pin both crates.
- [ ] Remove `linger`, extractors, and `app_data`.
- [ ] Add the connection view to handlers, middleware, and connection setup.
- [ ] Handle `PushError::QueueFull` from awaited pushes inside
      `on_connection_setup`.
- [ ] Add the fragmentation limits, and the new error, close and
  follow-up `Response` arms.
- [ ] Update `ProtocolHooks`, `ConnectionContext`, and assembler code.
- [ ] Move per-connection state out of the application factory, into the
      setup hook.
- [ ] Check server and client preambles, trailing bytes, and declared body
      lengths.
- [ ] Match client preamble write failures as `PreambleWrite`, not
      `PreambleEncode`.
- [ ] Check protocol hooks for work that now happens twice.
- [ ] Review shutdown, teardown, pushes, and client pools.
- [ ] Review client request hooks for streamed frames and new rejections.
- [ ] Audit code that names client preamble handler aliases, and add the new
      stream type argument where needed.
- [ ] Check stream terminators omit or match the request's correlation.
- [ ] Update dashboards, alerts, and log scraping.
- [ ] Declare exporter and subscriber dependencies used indirectly.
- [ ] Move off the deprecated methods.

## Common errors and fixes

- **Error:** ``expected `()`, found `ErasedProtocolError` ``
  - **Fix:** [name the erased error](#protocol-errors-may-be-typed).
- **Error:** ``unresolved import `wireframe::extractor` ``
  - **Fix:** [replace the extractor](#removed-extractors-and-app_data).
- **Error:** ``no method named `app_data` found for struct``
  - **Fix:** [capture an `Arc`](#removed-extractors-and-app_data).
- **Error:** `closure is expected to take 2 arguments, but it takes 1 argument`
  - **Fix:** [add the connection view](#handlers-take-a-connection-view).
- **Error:** `lifetime parameters do not match the trait definition`
  - **Fix:** write [`ServiceRequest<'_>`](#handlers-take-a-connection-view).
- **Error:** ``cannot find value `ConnectionContext` in this scope``
  - **Fix:** use
    [`ConnectionContext::default()`](#connection-contexts-and-serializers).
- **Error:** `cannot create non-exhaustive struct using struct expression`
  - **Fix:** if it names `ConnectionContext`, use
    [`ConnectionContext::default()`](#connection-contexts-and-serializers).
- **Error:** ``non-exhaustive patterns: `_` not covered``
  - **Fix:** add [the arms for the new variants](#error-enums-gained-variants).
- **Error:** ``expected `NoProtocolError`, found `()` ``
  - **Fix:** [name the protocol error](#the-default-protocol-error-changed).
- **Error:** `push rate limit reached`
  - **Fix:** raise the rate, wait with `push_low_priority`, or
    [retry later](#push-queues-and-sessions).
- **Error:** `client pool waiter limit exceeded (64)`
  - **Fix:** raise [`max_waiters`](#client-pool-behaviour), or shed load.

## Troubleshooting

If a change is not covered here, or a step does not work as described, please
[open an issue](https://github.com/leynos/wireframe/issues) with the v0.3.0
code being upgraded from. A gap in this guide is a bug in this guide.
