# Wireframe users' guide

This guide is for Rust developers building servers and clients for binary
protocols with Wireframe v0.4.0-alpha1. It starts from an empty project and
builds up to custom wire formats, production operation, and testing. You do not
need to know Tokio deeply to begin, though you will meet `async` code from the
first example.

The examples use the current packet API. A custom codec controls framing, but
the prepared server still expects the serializer to supply an `Envelope`. Check
this constraint before choosing a layout for an existing peer. The
[native adapter](rfcs/rfc-0003-native-message-adapter-boundary.md) describes
proposed work.

Every Rust example here is compiled, and most are run, by the project's test
suite, so what you copy is what was tested. If something does not behave as
described, please [open an issue](https://github.com/leynos/wireframe/issues).

## Find your path

Table 1 suggests where to begin. The sections are ordered to be read from top
to bottom, and each builds on the last, but you can also dip in.

| You want to…                           | Start with                                                                                      |
| -------------------------------------- | ----------------------------------------------------------------------------------------------- |
| See it work in two minutes             | [Your first server](#your-first-server)                                                         |
| Understand how the pieces fit          | [How Wireframe thinks](#how-wireframe-thinks)                                                   |
| Serve typed messages on several routes | [Routes and envelopes](#routes-and-envelopes), then [Middleware](#middleware)                   |
| Speak a protocol that already exists   | [Custom frame codecs](#custom-frame-codecs), then [Connection preambles](#connection-preambles) |
| Call a server from Rust                | [The client runtime](#the-client-runtime)                                                       |
| Send messages larger than a frame      | [Large messages](#large-messages)                                                               |
| Test without opening sockets           | [Testing your protocol](#testing-your-protocol)                                                 |
| Go to production                       | [Running servers](#running-servers), then [Observability](#observability)                       |
| Receive a request body in chunks       | [Streaming request body consumption](#streaming-request-body-consumption)                       |
| Stream replies or push to clients      | [Streaming responses and server pushes](#streaming-responses-and-server-pushes)                 |
| Fix something that is going wrong      | [Troubleshooting](#troubleshooting)                                                             |
| Upgrade from v0.3.0                    | The [migration guide](v0-4-0-migration-guide.md)                                                |

_Table 1: Where to begin, by goal._

## Before you begin

Wireframe needs Rust 1.95 or newer, and runs on Tokio. Both crates declare that
minimum to Cargo, so an older toolchain refuses to build them, and every change
to this repository is checked against it. Add Wireframe to `Cargo.toml`,
pinning the exact version during the alpha because one alpha may change what
the last one offered:

<!-- tested-example: guide-dependencies -->
```toml
[dependencies]
wireframe = "=0.4.0-alpha1"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
bincode = "2"
async-trait = "0.1"
```

`bincode` lets you derive encodable messages, and `async-trait` is what you
will write middleware with. Table 2 lists the optional Cargo features.

| Feature              | Default | Adds                                            |
| -------------------- | ------- | ----------------------------------------------- |
| `metrics`            | Yes     | Emits counters through the `metrics` facade.    |
| `serializer-bincode` | Yes     | The default `BincodeSerializer`.                |
| `serializer-serde`   | No      | The optional Serde bridge.                      |
| `pool`               | No      | Client connection pools through `connect_pool`. |
| `testkit`            | No      | Test drivers in `wireframe::testkit`.           |

_Table 2: Cargo features for applications._

The remaining features (`test-support`, `examples`, `advanced-tests`, and
`benchmark-counters`) exist for this repository's own tests and benchmarks.

## Your first server

This complete program starts a server on a free local port, sends it a message
from a client, and prints the reply:

<!-- tested-example: guide-first-server -->
```rust
use std::{convert::Infallible, error::Error, sync::Arc};

use async_trait::async_trait;
use wireframe::{
    app::{Envelope, Handler, WireframeApp},
    client::WireframeClient,
    message::Message,
    middleware::{HandlerService, Service, ServiceRequest, ServiceResponse, Transform},
    server::WireframeServer,
};

const GREET: u32 = 1;

#[derive(bincode::Encode, bincode::BorrowDecode)]
struct Greeting {
    name: String,
}

#[derive(bincode::Encode, bincode::BorrowDecode)]
struct Reply {
    text: String,
}

struct Greeter;

struct GreeterService<S> {
    inner: S,
}

#[async_trait]
impl<S> Service for GreeterService<S>
where
    S: Service<Error = Infallible> + Send + Sync + 'static,
{
    type Error = Infallible;

    async fn call(&self, request: ServiceRequest<'_>) -> Result<ServiceResponse, Infallible> {
        let greeting = Greeting::from_bytes(request.frame()).map(|(greeting, _)| greeting);
        let mut response = self.inner.call(request).await?;
        if let Ok(greeting) = greeting {
            let reply = Reply {
                text: format!("Hello, {}!", greeting.name),
            };
            *response.frame_mut() = reply.to_bytes().expect("a short reply encodes");
        }
        Ok(response)
    }
}

#[async_trait]
impl Transform<HandlerService<Envelope>> for Greeter {
    type Output = HandlerService<Envelope>;

    async fn transform(&self, service: HandlerService<Envelope>) -> Self::Output {
        let id = service.id();
        HandlerService::from_service(id, GreeterService { inner: service })
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let handler: Handler<Envelope> = Arc::new(|_envelope: &Envelope, _| Box::pin(async {}));
    let app: WireframeApp = WireframeApp::new()?.route(GREET, handler)?.wrap(Greeter)?;

    let server = WireframeServer::from_app(app).bind("127.0.0.1:0".parse()?)?;
    let address = server.local_addr().expect("a bound server has an address");
    let shutdown = server.spawn().await?;

    let mut client = WireframeClient::builder().connect(address).await?;
    let greeting = Greeting {
        name: "Wireframe".into(),
    };
    let request = Envelope::new(GREET, None, greeting.to_bytes()?);
    let response: Envelope = client.call_correlated(request).await?;
    let (reply, _) = Reply::from_bytes(response.payload_bytes())?;
    println!("{}", reply.text);

    client.close().await;
    shutdown.stop();
    shutdown.drained().await?;
    Ok(())
}
```

Save it as `src/main.rs` and `cargo run` it. You should see
`Hello, Wireframe!`. There is a fair amount going on, so here it is in order:

1. **Messages.** `Greeting` and `Reply` are ordinary structs. Deriving bincode's
   traits is enough for Wireframe to provide `to_bytes` and `from_bytes`.
2. **Route.** `route(GREET, handler)` says that message ID 1 goes to this
   handler. The ID travels beside the payload, so it is not part of either type.
3. **Handler.** A handler registered with `route` receives `&Envelope` and
   returns a boxed future of `()`. It can observe the request, but it does not
   produce the reply. Ours does nothing.
4. **Middleware.** `Greeter` wraps the route. It decodes the request, calls the
   inner service, and replaces the response bytes. This is where a `route`
   reply comes from, and it is the part most people find surprising at first.
   When one handler should build its own reply, use
   [a response-producing route](#response-producing-routes) instead.
5. **Server.** Port 0 asks the operating system for any free port. `spawn` runs
   the server in the background and returns a handle for shutting it down.
6. **Client.** `call_correlated` stamps a correlation identifier on the request,
   sends it, reads the reply, and checks that the identifier came back.

Without `Greeter`, the program would still run: the default response repeats
the request's payload, so an unwrapped `route` is an echo. That makes a good
first experiment, and it is why the `echo` example in `examples/` is so short.

Next, [How Wireframe thinks](#how-wireframe-thinks) gives you the vocabulary
for everything else.

## How Wireframe thinks

Wireframe uses a separate word for what you are holding at each layer, and
these words are used consistently in the API and in this guide. Table 3 defines
them.

| Layer                 | Term     | Meaning                                                                               |
| --------------------- | -------- | ------------------------------------------------------------------------------------- |
| Transport             | Frame    | The unit on the wire, produced and consumed by a `FrameCodec`.                        |
| Routing               | Envelope | A wrapper carrying a message ID, an optional correlation ID, and payload bytes.       |
| Domain                | Message  | The typed value you encode into, and decode from, payload bytes.                      |
| Transport subdivision | Fragment | A bounded slice of a large payload, plus the metadata needed to put it back together. |

_Table 3: The four layers and their terms._

`Packet` is the trait an envelope implements, and `Envelope` is the type
bundled with Wireframe. You can bring your own.

For screen readers: the following flowchart shows an inbound frame passing
through decoding, envelope deserialization, reassembly, and routing into
middleware and the handler, and the reply passing back out through
serialization and encoding.

<!-- tested-example: guide-request-journey -->
```mermaid
flowchart LR
    Socket([Socket]) --> Decode[Codec decode]
    Decode --> Envelope[Deserialize envelope]
    Envelope --> Reassemble[Reassemble fragments]
    Reassemble --> Assemble[Assemble message]
    Assemble --> Route{Route by ID}
    Route --> Middleware[Middleware]
    Middleware --> Handler[Handler]
    Handler --> Middleware
    Middleware --> Fragment[Fragment]
    Fragment --> Serialize[Serialize]
    Serialize --> Wrap[Codec wrap]
    Wrap --> Hook[before_send]
    Hook --> Encode[Codec encode]
    Encode --> Socket
```

_Figure 1: One buffered request's journey through a Wireframe connection._

Three facts follow from this, and they explain most of the API:

- **A `route` handler observes, and middleware answers.** Its signature returns
  `()`, and its future may borrow the envelope for as long as the call lasts.
  Such a request sends exactly one response, even if it is empty. A handler
  registered with `route_response` returns the reply itself, which may be one
  frame, several, a stream, or nothing.
- **Every handler is told which connection it serves.** Alongside the request,
  a handler receives a `ConnectionView`: the connection's identifier, its peer
  address, and the value your setup hook built for it. See
  [connection state](#reading-connection-state-in-a-handler).
- **The order is fixed.** Transport fragments are reassembled before message
  assembly. A buffered handler receives the whole message, and a
  [streaming handler](#streaming-request-body-consumption) can run as its
  message frames arrive. On the way out, fragmentation happens before
  serialization, so each fragment is its own frame.
- **An application is immutable once it runs.** You configure a `WireframeApp`
  builder, and the server prepares it once and shares the result among all
  connections. Each connection keeps its own framing, queues, and buffers, and
  serves one request at a time.

### Where to import things from

The crate root is deliberately small: `Result`, `WireframeError`, and
`NoProtocolError`. Other items live in a module named for their domain, such as
`wireframe::app` or `wireframe::client`. For convenience,
`wireframe::prelude::*` gathers the most common ones.

## Routes and envelopes

### Registering routes

`route` maps a message ID to a handler, and returns an error if the ID is
already taken. IDs are shared across `route`,
[`route_response`](#response-producing-routes), and
[`streaming_route`](#streaming-request-body-consumption). A handler takes the
envelope and a [`ConnectionView`](#reading-connection-state-in-a-handler); name
the view `_` when you do not need it:

<!-- tested-example: guide-routes -->
```rust
use std::sync::Arc;

use wireframe::{
    WireframeError,
    app::{Envelope, Handler, Packet, WireframeApp},
};

const LOGIN: u32 = 1;
const TELEMETRY: u32 = 2;

fn handler(name: &'static str) -> Handler<Envelope> {
    Arc::new(move |envelope: &Envelope, _| {
        // The future may borrow the envelope until the handler call ends.
        Box::pin(async move { println!("{name} handled message {}", envelope.id()) })
    })
}

fn main() -> wireframe::Result<()> {
    let app: WireframeApp = WireframeApp::new()?
        .route(LOGIN, handler("login"))?
        .route(TELEMETRY, handler("telemetry"))?;

    let refused = app.route(LOGIN, handler("impostor"));
    assert!(matches!(refused, Err(WireframeError::DuplicateRoute(LOGIN))));
    Ok(())
}
```

A frame with no matching route is logged and dropped without a response unless
you register a [fallback handler](#fallback-handlers). A frame that fails to
decode counts towards a failure limit: a connection closes after ten failures
with no successfully dispatched message in between.

### Fallback handlers

`fallback` registers a response-producing handler for any buffered message
whose identifier has no registered route. It has the same handler shape as
`route_response`, so it may reply with one frame, several, a stream, or nothing:

<!-- tested-example: guide-fallback-route-example -->
```rust
use std::sync::Arc;

use wireframe::{
    app::{Envelope, Packet, ResponseHandler, WireframeApp},
    client::WireframeClient,
    correlation::CorrelatableFrame,
    response::Response,
    server::WireframeServer,
};

const LOGIN: u32 = 1;
const UNKNOWN: u32 = 9_999;

fn login() -> ResponseHandler<Envelope> {
    Arc::new(|request: &Envelope, _| {
        let reply = Envelope::new(LOGIN, request.correlation_id(), b"ok".to_vec());
        Box::pin(async move { Response::Single(reply) })
    })
}

fn unknown_operation() -> ResponseHandler<Envelope> {
    Arc::new(|request: &Envelope, _| {
        // The fallback keeps the identifier and correlation the peer sent.
        let status = format!("unknown operation {}", request.id()).into_bytes();
        let reply = Envelope::new(request.id(), request.correlation_id(), status);
        Box::pin(async move { Response::Single(reply) })
    })
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let app: WireframeApp = WireframeApp::new()?
        .route_response(LOGIN, login())?
        .fallback(unknown_operation());
    let server = WireframeServer::from_app(app).bind("127.0.0.1:0".parse()?)?;
    let address = server.local_addr().expect("a bound server has an address");
    let shutdown = server.spawn().await?;

    let mut client = WireframeClient::builder().connect(address).await?;
    let request = Envelope::new(UNKNOWN, Some(7), Vec::new());
    let response: Envelope = client.call_correlated(request).await?;
    assert_eq!(response.id(), UNKNOWN);
    assert_eq!(response.payload_bytes(), b"unknown operation 9999");

    client.close().await;
    shutdown.stop();
    shutdown.drained().await?;
    Ok(())
}
```

The original identifier and correlation identifier reach the handler, so a
protocol can answer an unknown operation without registering one handler per
identifier or rewriting the identifier in its codec. A registered route always
wins; registering another fallback replaces the first; and no identifier is
reserved. Return `Response::Empty` to answer nothing: the connection stays open
and serves the next message. With no fallback registered, an unmatched
identifier is logged and dropped exactly as before.

Two limits apply:

- `wrap` middleware does not run for the fallback, so authentication or
  authorization performed in middleware does not protect it. Re-check inside
  the handler if that matters.
- The fallback answers buffered messages only and never receives a streaming
  request body. Only an identifier registered with `streaming_route` opens a
  body stream; an unregistered identifier is treated as buffered (and assembled
  when an assembler is installed), so it can reach the fallback. The defensive
  refusal of a streaming message that finds no handler is unchanged.

See [ADR 024](adrs/adr-0024-unknown-route-fallback-handler.md) for the
rationale and the rejected alternatives. Each fallback dispatch also emits a
`debug` event naming the message identifier and correlation identifier, and the
no-fallback warning keeps its existing text and fields.

### Custom envelopes

To give handlers your own type rather than `Envelope`, implement `Packet` (and
`CorrelatableFrame`, which it requires) on it, and name it in the application's
parameters.

This changes what handlers see, not what travels on the wire. A connection
still decodes the serializer's `Envelope`, rebuilds your type from its parts
for the handler, and sends the reply as an `Envelope`, which is also what a
response-producing route returns. To change the layout on the wire, write a
[custom frame codec](#custom-frame-codecs) as well:

<!-- tested-example: guide-custom-envelope -->
```rust
use std::sync::Arc;

use wireframe::{
    app::{Handler, Packet, PacketParts, WireframeApp},
    correlation::CorrelatableFrame,
    serializer::BincodeSerializer,
};

#[derive(bincode::Encode, bincode::BorrowDecode)]
struct Stroke {
    opcode: u16,
    tag: Option<u64>,
    payload: Vec<u8>,
}

impl CorrelatableFrame for Stroke {
    fn correlation_id(&self) -> Option<u64> { self.tag }

    fn set_correlation_id(&mut self, tag: Option<u64>) { self.tag = tag; }
}

impl Packet for Stroke {
    fn id(&self) -> u32 { u32::from(self.opcode) }

    fn into_parts(self) -> PacketParts {
        PacketParts::new(u32::from(self.opcode), self.tag, self.payload)
    }

    fn from_parts(parts: PacketParts) -> Self {
        Self {
            opcode: u16::try_from(parts.id()).unwrap_or(u16::MAX),
            tag: parts.correlation_id(),
            payload: parts.into_payload(),
        }
    }
}

type StrokeApp = WireframeApp<BincodeSerializer, (), Stroke>;

fn main() -> wireframe::Result<()> {
    let draw: Handler<Stroke> = Arc::new(|stroke: &Stroke, _| {
        let opcode = stroke.opcode;
        Box::pin(async move { println!("drawing opcode {opcode}") })
    });
    let _app = StrokeApp::new()?.route(107, draw)?;
    Ok(())
}
```

### Correlation identifiers

A correlation identifier ties a response to its request. `None` means the frame
is not part of an exchange, such as an unsolicited event, so prefer `None` to
`Some(0)` when there is no identifier. `PacketParts::inherit_correlation` fills
in a missing identifier from the request and logs a mismatch, which is how a
reply keeps the right identifier even if middleware forgets about it.

## Middleware

Middleware is how you read typed requests and write typed replies, and it is
also the place for concerns that span routes, such as counting or
authentication.

### Writing a `Transform`

`wrap` accepts a `Transform` whose output is a `HandlerService`. Two types do
the work: the `Transform` runs once when the application is prepared, and wraps
each route's service in your `Service`, which then runs for every request:

<!-- tested-example: guide-middleware-transform -->
```rust
use std::{
    convert::Infallible,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use async_trait::async_trait;
use wireframe::{
    app::{Envelope, Handler, Packet, WireframeApp},
    middleware::{HandlerService, Service, ServiceRequest, ServiceResponse, Transform},
};

/// Counts every request that passes through, on any route.
struct Tally {
    tallied: Arc<AtomicUsize>,
}

struct TallyService<S> {
    inner: S,
    tallied: Arc<AtomicUsize>,
}

#[async_trait]
impl<S> Service for TallyService<S>
where
    S: Service<Error = Infallible> + Send + Sync + 'static,
{
    type Error = Infallible;

    async fn call(&self, request: ServiceRequest<'_>) -> Result<ServiceResponse, Infallible> {
        self.tallied.fetch_add(1, Ordering::Relaxed);
        self.inner.call(request).await
    }
}

#[async_trait]
impl<E: Packet> Transform<HandlerService<E>> for Tally {
    type Output = HandlerService<E>;

    async fn transform(&self, service: HandlerService<E>) -> Self::Output {
        let id = service.id();
        let tallied = Arc::clone(&self.tallied);
        HandlerService::from_service(
            id,
            TallyService {
                inner: service,
                tallied,
            },
        )
    }
}

fn main() -> wireframe::Result<()> {
    let tallied = Arc::new(AtomicUsize::new(0));
    let handler: Handler<Envelope> = Arc::new(|_: &Envelope, _| Box::pin(async {}));
    let _app: WireframeApp = WireframeApp::new()?
        .route(1, handler)?
        .wrap(Tally { tallied })?;
    Ok(())
}
```

Each middleware layer wraps the application's routes, and the first `wrap` call
ends up outermost, so it sees the request first and the response last. To
reply, call the inner service and then replace `response.frame_mut()`, as
[the first server](#your-first-server) does. A service can edit the incoming
bytes through `request.frame_mut()` too. `ServiceRequest` and `ServiceResponse`
also expose the correlation identifier.

The chain wraps registered routes only. A
[fallback handler](#fallback-handlers) runs without it, so authentication or
authorization performed in middleware does not apply to an unmatched
identifier. If the fallback must be protected, check authorization inside the
handler as well.

### What `from_fn` is for

`middleware::from_fn` turns an async function into a `Transform`, which is
handy for composing services of your own and for testing. The function receives
a request detached from its connection, and reads the `ConnectionView` from
`next.connection()`. A callback that forwards with `next.call` uses
`middleware::from_fn_boxed` instead: awaiting the continuation borrows it
across the await, so the callback's future cannot be one fixed type for every
call, and the boxed adapter accepts the lifetime-varying future at the cost of
one box per call. Either adapter produces a different service type from the
`HandlerService` that `wrap` requires, so **neither can be passed to
`WireframeApp::wrap`**. For routed middleware, write a `Transform` as above.

<!-- tested-example: guide-middleware-from-fn -->
```rust
use std::convert::Infallible;

use wireframe::{
    app::Envelope,
    message::Message,
    middleware::{BoxedMiddlewareFuture, HandlerService, Next, ServiceRequest, ServiceResponse,
        from_fn_boxed},
};

#[derive(bincode::Encode, bincode::BorrowDecode)]
struct Ping(u8);

#[derive(bincode::Encode, bincode::BorrowDecode)]
struct Pong(u8);

fn decode_and_respond<'a>(
    request: ServiceRequest<'static>,
    next: Next<'a, HandlerService<Envelope>>,
) -> BoxedMiddlewareFuture<'a, Infallible> {
    Box::pin(async move {
        let ping = Ping::from_bytes(request.frame()).map(|(message, _)| message).ok();
        let mut response = next.call(request).await?;

        if let Some(Ping(value)) = ping {
            *response.frame_mut() = Pong(value.wrapping_add(1)).to_bytes().expect("encode Pong");
        }
        Ok(response)
    })
}

let _middleware = from_fn_boxed(decode_and_respond);
```

### Versioning a message

Middleware is also a tidy way to retire an old message format without breaking
its clients. Accept versions N and N-1 on the way in, rewrite the older one so
that handlers only ever see the current schema, send only version N out, and
count legacy traffic so that you know when it is safe to remove the adapter:

<!-- tested-example: guide-middleware-versions -->
```rust
use std::convert::Infallible;

use async_trait::async_trait;
use wireframe::{
    app::Envelope,
    message::Message,
    middleware::{HandlerService, Service, ServiceRequest, ServiceResponse, Transform},
};

#[derive(bincode::Encode, bincode::BorrowDecode)]
struct PointV1 {
    id: u64,
    name: String,
}

/// Version 2 adds a field, so a version 1 payload is too short to decode as this.
#[derive(bincode::Encode, bincode::BorrowDecode)]
struct PointV2 {
    id: u64,
    display_name: String,
    intensity: u32,
}

struct UpgradePoints;

struct UpgradeService<S> {
    inner: S,
}

#[async_trait]
impl<S> Service for UpgradeService<S>
where
    S: Service<Error = Infallible> + Send + Sync + 'static,
{
    type Error = Infallible;

    async fn call(&self, mut request: ServiceRequest<'_>) -> Result<ServiceResponse, Infallible> {
        if PointV2::from_bytes(request.frame()).is_err()
            && let Ok((v1, _)) = PointV1::from_bytes(request.frame())
        {
            let v2 = PointV2 {
                id: v1.id,
                display_name: v1.name,
                intensity: 0,
            };
            *request.frame_mut() = v2.to_bytes().expect("encode PointV2");
        }
        self.inner.call(request).await
    }
}

#[async_trait]
impl Transform<HandlerService<Envelope>> for UpgradePoints {
    type Output = HandlerService<Envelope>;

    async fn transform(&self, service: HandlerService<Envelope>) -> Self::Output {
        let id = service.id();
        HandlerService::from_service(id, UpgradeService { inner: service })
    }
}
```

Note the order of the checks. Bincode happily decodes a prefix, so trying the
older format first could misread a newer message.

## Packets, payloads, and serialization

A serializer converts envelopes to and from bytes. `WireframeApp` uses
`BincodeSerializer` by default. To use another, install it with
`.serializer(s)` on the builder, or start from
`WireframeApp::with_serializer(s)`.

Message types use the adapter traits `EncodeWith<S>` and `DecodeWith<S>`. Any
type deriving bincode's traits implements `Message`, which provides `to_bytes`
and `from_bytes`, and this is usually all you need. For Serde types, enable the
`serializer-serde` feature, wrap values in `SerdeMessage<T>` (or call
`into_serde_message()`), and implement `SerdeSerializerBridge` on your
serializer.

A few details matter if you write your own serializer:

- Implement `MessageCompatibilitySerializer` if it should accept `Message`
  payloads.
- `Serializer` is not object-safe, so `dyn Serializer` is unavailable. If you
  need runtime polymorphism, wrap concrete serializers in your own adapter.
- Implement `Serializer::deserialize_with_context` to inspect metadata through
  `DeserializeContext`.
- `FrameMetadata::parse` can extract routing information cheaply. After a
  successful parse the framework still fully deserializes, unless
  `should_deserialize_after_parse` returns `false`. If parsing fails, it falls
  back to full deserialization, except when a decode limit was exceeded.
  `BincodeSerializer::parse` itself performs a full decode.

### Limits on what a peer can make you decode

The bundled bincode decoders apply a fixed 16 MiB limit (`MAX_FRAME_LENGTH`) to
peer-provided container lengths. This bounds the work and allocation a declared
length can cause. It is separate from your configured frame size, which still
decides which frames are accepted. Reassembled messages use the same 16 MiB
limit, even if their configured size limit is larger.

An inbound `Envelope` frame must contain exactly one value, so trailing bytes
are a decoding error. The limit relies on bincode's accounting, and is not a
general allocator quota, so protocols with further resource needs should
validate peer input themselves.

The fixed budget is also not relative to the size of the input. A small frame
can declare a container length just below 16 MiB and make the decoder reserve
and initialize that capacity before it discovers the entry bytes are missing.
Protocols that nest a second encoded payload inside an envelope should validate
the peer-declared counts and string lengths against the bytes that remain
before decoding. The `packet_enum` example does this in its serializer: it
walks the inner frame without allocating, rejects header counts above its
policy cap or above the remaining bytes, and turns the rejection into a
connection-level decode failure so the per-connection malformed-input limit
applies.

## Custom frame codecs

The default codec is a 4-byte big-endian length prefix, with a 1024-byte
maximum frame. To change the limit, use `buffer_capacity`; to change the
format, implement `FrameCodec`.

Changing either clears anything derived from the old framing. `buffer_capacity`
and `with_codec` both clear the fragmentation configuration, and `with_codec`
also removes hooks installed with `with_protocol`, the push-queue template, and
the session registry, because the frame type may change. Call `with_codec`
first, then configure the rest.

### Writing a `FrameCodec`

A codec supplies a frame type and a Tokio decoder and encoder. This one uses
two bytes of length and four bytes of tag. The example imports `Bytes` and
Tokio's codec traits directly, so add `bytes = "1.10.1"` and
`tokio-util = { version = "0.7.16", features = ["codec"] }` as direct
dependencies. These version requirements match this workspace's manifest and
allow compatible minor and patch updates.

<!-- tested-example: guide-frame-codec -->
```rust
use std::{io, sync::Arc};

use bytes::{Buf, BufMut, Bytes, BytesMut};
use tokio_util::codec::{Decoder, Encoder};
use wireframe::{
    app::{Envelope, Handler, WireframeApp},
    codec::FrameCodec,
    serializer::BincodeSerializer,
};

const HEADER_LEN: usize = 6;

#[derive(Debug, Clone)]
struct TaggedFrame {
    tag: u32,
    payload: Bytes,
}

#[derive(Clone)]
struct TagCodec {
    max_frame_length: usize,
}

struct TagDecoder {
    max_frame_length: usize,
}

impl Decoder for TagDecoder {
    type Item = TaggedFrame;
    type Error = io::Error;

    fn decode(&mut self, src: &mut BytesMut) -> io::Result<Option<TaggedFrame>> {
        if src.len() < HEADER_LEN {
            return Ok(None);
        }
        let len = usize::from(u16::from_be_bytes([src[0], src[1]]));
        // Your decoder is what enforces the frame limit.
        if len > self.max_frame_length {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too large"));
        }
        if src.len() < HEADER_LEN + len {
            src.reserve(HEADER_LEN + len - src.len());
            return Ok(None);
        }
        src.advance(2);
        let tag = src.get_u32();
        let payload = src.split_to(len).freeze();
        Ok(Some(TaggedFrame { tag, payload }))
    }
}

struct TagEncoder {
    max_frame_length: usize,
}

impl Encoder<TaggedFrame> for TagEncoder {
    type Error = io::Error;

    fn encode(&mut self, frame: TaggedFrame, dst: &mut BytesMut) -> io::Result<()> {
        if frame.payload.len() > self.max_frame_length {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "frame too large"));
        }
        let len = u16::try_from(frame.payload.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "payload too large"))?;
        dst.reserve(HEADER_LEN + frame.payload.len());
        dst.put_u16(len);
        dst.put_u32(frame.tag);
        dst.extend_from_slice(&frame.payload);
        Ok(())
    }
}

impl FrameCodec for TagCodec {
    type Frame = TaggedFrame;
    type Decoder = TagDecoder;
    type Encoder = TagEncoder;

    fn decoder(&self) -> TagDecoder {
        TagDecoder {
            max_frame_length: self.max_frame_length,
        }
    }

    fn encoder(&self) -> TagEncoder {
        TagEncoder {
            max_frame_length: self.max_frame_length,
        }
    }

    fn frame_payload(frame: &TaggedFrame) -> &[u8] { &frame.payload }

    fn frame_payload_bytes(frame: &TaggedFrame) -> Bytes { frame.payload.clone() }

    fn wrap_payload(&self, payload: Bytes) -> TaggedFrame { TaggedFrame { tag: 0, payload } }

    fn correlation_id(frame: &TaggedFrame) -> Option<u64> { Some(u64::from(frame.tag)) }

    fn max_frame_length(&self) -> usize { self.max_frame_length }
}

fn main() -> wireframe::Result<()> {
    let codec = TagCodec {
        max_frame_length: 4096,
    };
    let echo: Handler<Envelope> = Arc::new(|_: &Envelope, _| Box::pin(async {}));
    let app: WireframeApp<_, _, Envelope, TagCodec> = WireframeApp::<BincodeSerializer>::new()?
        .with_codec(codec)
        .route(1, echo)?;
    assert_eq!(app.codec().max_frame_length(), 4096);

    let mut encoder = app.codec().encoder();
    let mut encoded = BytesMut::new();
    encoder
        .encode(
            TaggedFrame {
                tag: 0,
                payload: Bytes::from(vec![0; 4096]),
            },
            &mut encoded,
        )
        .map_err(wireframe::WireframeError::from_io)?;
    assert_eq!(encoded.len(), HEADER_LEN + 4096);

    let error = encoder
        .encode(
            TaggedFrame {
                tag: 0,
                payload: Bytes::from(vec![0; 4097]),
            },
            &mut BytesMut::new(),
        )
        .expect_err("the encoder rejects payloads beyond its configured limit");
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    Ok(())
}
```

When you write a codec, keep these rules in mind:

- `frame_payload` returns only the logical payload, without protocol headers.
- `wrap_payload` adds any headers the wire format needs.
- `correlation_id` is for protocols that store it outside the payload. Wireframe
  uses it only when the deserialized envelope lacks an identifier.
- `max_frame_length` bounds a single frame, never a multi-frame message. The
  codec decides what it measures: `TagCodec` above bounds the payload, so its
  six-byte header comes on top. Wireframe uses the value to size the read
  buffer and to derive the budgets, fragmentation defaults and
  [message-assembly limits](#assembly-size-cap-and-expiry) you have not set
  yourself. Both decoder and encoder must enforce the limit.
- `max_payload_length` is the largest payload `wrap_payload` can take while the
  encoder still accepts the frame. It defaults to `max_frame_length`. Override
  it when the encoder accepts less: it counts bytes the codec adds, such as a
  tag or sequence number, against its limit, or the length field cannot declare
  a payload as large as the configured limit. The client's `send_streaming`
  sizes its chunks from it.
- Wireframe clones the codec per connection, so make sure `Clone` produces
  independent state if the codec holds any, such as sequence counters.

See `examples/fixed_header_codec.rs`, `examples/mysql_codec.rs`, and
`examples/resp_codec.rs` for worked framing examples. The fixed-header example
illustrates a custom 20-byte header and is not a real protocol. The MySQL
example implements only the classic packet header: a three-byte little-endian
payload length and a sequence byte, without reassembling continuation packets
or empty terminator packets and without tracking sequence numbers. The RESP
example implements a RESP2 subset (`+`, `-`, `:`, `$`, `*`); it rejects RESP3
types, restricts simple strings and errors to UTF-8, and applies local size,
element and depth limits. It is not a conformant Redis codec. The fixed-header
and MySQL codecs are also available from `wireframe::codec::examples`.

### Zero-copy payloads

Storing the payload as `Bytes`, as `TaggedFrame` does, and overriding
`frame_payload_bytes` avoids copying it. The clone only increments a reference
count. In the decoder, use `BytesMut::split_to(...).freeze()` rather than
`.to_vec()`. The default `frame_payload_bytes` copies from the `frame_payload`
slice, so codecs using `Vec<u8>` keep working.

`WireframeClient` takes each received payload through `into_payload_buffer`,
because its after-receive hooks may rewrite the payload in place. The default
copies the `frame_payload` slice into a `BytesMut`. Override it when the frame
owns its payload: `BytesMut::from(frame.payload)` reuses a `Bytes` allocation
that has no other owner and copies only when the storage is shared.

### Codec errors

`CodecError` classifies failures as `Framing`, `Protocol`, `Io`, or `Eof`, the
last of which distinguishes a clean close from a close in the middle of a frame
or header. Unless you install a [recovery policy](#codec-recovery-policies),
**any decoder error closes the connection**.

Return structured errors from your own decoder, because two features depend on
them. The `wireframe_codec_errors_total` metric labels each failure by its
category, and the protocol's [`on_eof` hook](#when-a-peer-vanishes-mid-frame)
runs only for a decoder that reports truncation as `CodecError::Eof`.

## Connection preambles

Some protocols begin with a handshake before any frames, such as a magic number
and version. The server reads and decodes a preamble first, then hands anything
left over to the codec:

<!-- tested-example: guide-server-preamble -->
```rust
use std::time::Duration;

use futures::FutureExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use wireframe::{
    app::WireframeApp,
    client::{PreambleExchangeError, WireframeClient},
    server::WireframeServer,
};

#[derive(bincode::Encode, bincode::BorrowDecode, Debug, Clone, PartialEq)]
struct Hello {
    magic: [u8; 4],
    version: u16,
}

const MAGIC: [u8; 4] = *b"WIRE";

fn build_app() -> WireframeApp {
    WireframeApp::default()
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let server = WireframeServer::new(build_app)
        .with_preamble::<Hello>()
        .preamble_timeout(Duration::from_secs(2))
        .on_preamble_decode_success(|hello: &Hello, stream| {
            let accepted = hello.magic == MAGIC;
            async move {
                stream.write_all(&[u8::from(accepted)]).await?;
                if accepted {
                    Ok(())
                } else {
                    // An error here closes the connection, so write first.
                    Err(std::io::Error::other("unknown protocol"))
                }
            }
            .boxed()
        })
        .bind("127.0.0.1:0".parse()?)?;
    let address = server.local_addr().expect("a bound server has an address");
    let shutdown = server.spawn().await?;

    let client = WireframeClient::builder()
        .with_preamble(Hello {
            magic: MAGIC,
            version: 3,
        })
        .on_preamble_reply(|_hello, stream| {
            async move {
                let mut acknowledgement = [0];
                stream
                    .read_exact(&mut acknowledgement)
                    .await
                    .map_err(PreambleExchangeError::Io)?;
                if acknowledgement[0] != 1 {
                    return Err(PreambleExchangeError::rejected("server rejected preamble"));
                }
                Ok(Vec::new())
            }
            .boxed()
        })
        .connect(address)
        .await?;
    client.close().await;

    shutdown.stop();
    shutdown.drained().await?;
    Ok(())
}
```

Keep these in mind:

- **The legacy `with_preamble` path is order-sensitive.** Call it before
  registering its success or failure hooks, because it clears earlier hooks.
- **Use `with_preamble_decoder` for typed rejection reasons.** It pairs a
  synchronous decoder with one rejection handler. This pair takes precedence
  over the legacy failure callback regardless of registration order, and a later
  `with_preamble` clears the pair and both legacy hooks. Registering a second
  decoder replaces the first pair.
- **A success handler that returns an error closes the connection.** The server
  writes nothing on your behalf, so send any rejection message before returning.
- **`on_preamble_decode_failure`** receives bincode errors and synthesized
  timeout errors on the legacy path. The typed handler receives a
  `PreambleRejection`, which distinguishes a consumer reason from timeout,
  transport I/O, size-limit, malformed-input, and invalid decoder output.
- **Timeouts cover reads only.** A typed timeout arrives as
  `PreambleRejection::TimedOut`; callbacks are outside the deadline. Shutdown
  can cancel a callback before its best-effort reply is written.
- **Decoders see raw wire bytes.** They run synchronously before every read,
  beginning with an empty buffer. Wireframe caps its read buffer at 1 KiB, but
  it cannot bound decoder CPU work or allocations beyond that buffer.
  `PreambleDecodeStep::try_map` maps a complete step; with
  `decode_bincode_prefix`, that means after full bincode decoding. A staged
  handshake can inspect its raw prefix in a custom decoder.
- **Reads have a deadline by default.** The read is bounded by
  `DEFAULT_PREAMBLE_TIMEOUT` (10 seconds) by default. `preamble_timeout`
  replaces that, and `disable_preamble_timeout` removes it. `Duration::ZERO`
  clamps to 1 ms. The deadline covers only the read: a synchronous decoder that
  does not return cannot be interrupted by a timeout or shutdown.
- **An empty preamble reads nothing with the default bincode decoder.** Without
  `with_preamble`, or with a type that encodes to no bytes, the connection goes
  straight to the application. A custom decoder may still request bytes. A
  client may stay silent and wait for the server to speak first, through
  [a push](#server-connections-and-push-queues).
- **The framework read buffer is small.** It is capped at 1 KiB; custom decoder
  CPU work and allocations beyond that buffer are not bounded by Wireframe.

The [preamble validator guide](preamble-validator.md) goes further, and
[Client preamble exchange](#client-preamble-exchange) covers the other end.

### Handing a connection to a raw phase

Some protocols negotiate during the preamble and then stop being framed: a
Hotline sub-version 3 handshake becomes an HTXF data stream, a PostgreSQL
`CancelRequest` never becomes a session, and a SOCKS5 reply turns the
connection into an opaque relay. `on_preamble_decode_outcome` lets the success
callback choose that path. It returns a `PreambleOutcome`: `Framed` continues
into the application, while `Handover` carries a handler that takes the owned
`TcpStream` and the exact unread bytes. The callback writes its handshake reply
through a borrowed write-only view, so it cannot consume bytes that belong to
the hand-over handler.

The runner future runs inside the tracked connection task. The connection stays
counted while it owns the stream, server shutdown cancels the future, and
`drained()` resolves only after the runner and its teardown finish.
`PreambleOutcome::handover` supplies a no-op teardown;
`PreambleOutcome::handover_with_teardown` adds a one-shot asynchronous teardown
that runs exactly once after the runner completes, fails, panics, or is
cancelled. Teardown starts after the transport has been dropped, so it may wait
for the peer to observe the close, and the connection stays counted until it
finishes. A runner panic runs the teardown once and is then re-raised to the
existing task supervision. A handed-over connection never enters
`WireframeApp`, so the application's setup and teardown hooks do not run for
it. An error returned by the outcome callback rejects the connection exactly
like the legacy success callback. Hand-over and raw-phase completion are logged
at `debug!`: the `connection.handover` event carries `peer_addr` and
`outcome = "raw_phase"`, and `raw_phase.finished` carries
`outcome = "completed"`, `"panicked"`, or `"cancelled"`. Neither event includes
the stream or the buffered bytes.

<!-- tested-example: guide-server-raw-handover -->
```rust,no_run
use futures::FutureExt;
use tokio::io::{AsyncRead, AsyncReadExt};
use wireframe::{
    app::WireframeApp,
    server::{PreambleOutcome, WireframeServer},
};

#[derive(bincode::Encode, bincode::Decode)]
struct Hello {
    magic: [u8; 4],
}

/// Read exactly `buf`: handed-over bytes first, then the socket.
async fn read_exact_raw<S>(
    stream: &mut S,
    unread: &mut Vec<u8>,
    buf: &mut [u8],
) -> std::io::Result<()>
where
    S: AsyncRead + Unpin,
{
    let from_unread = unread.len().min(buf.len());
    let (prefix, rest) = buf.split_at_mut(from_unread);
    prefix.copy_from_slice(&unread[..from_unread]);
    unread.drain(..from_unread);
    stream.read_exact(rest).await.map(|_| ())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let server = WireframeServer::new(|| -> WireframeApp { WireframeApp::default() })
        .with_preamble::<Hello>()
        .on_preamble_decode_outcome(|_hello: &Hello, _stream| {
            async move {
                Ok(PreambleOutcome::handover(|mut stream, unread| {
                    Box::pin(async move {
                        let mut unread = unread;
                        let mut header = [0_u8; 16];
                        if read_exact_raw(&mut stream, &mut unread, &mut header)
                            .await
                            .is_err()
                        {
                            return;
                        }
                        // `unread` now starts at the first body byte. Keep it
                        // for the next raw read instead of dropping it.
                        let _body_prefix = unread;
                    })
                }))
            }
            .boxed()
        })
        .bind("127.0.0.1:0".parse()?)?;
    let shutdown = server.spawn().await?;
    shutdown.stop();
    shutdown.drained().await?;
    Ok(())
}
```

Both success methods write the same slot, so the last one called wins. Calling
`with_preamble` again clears the slot.

### Select a reply with a typed rejection reason

The decoder can reject three distinct input bytes with an enum reason. The
handler sends no reply for one reason and writes different replies for the
other two. The client reads and interprets those bytes itself; Wireframe does
not define protocol rejection codes.

<!-- tested-example: guide-server-typed-preamble -->
```rust
use std::{io, time::Duration};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use wireframe::{
    app::WireframeApp,
    preamble::{PreambleDecodeStep, PreambleRejection},
    server::WireframeServer,
};

#[derive(Debug)]
enum RejectReason {
    NoReply,
    ReplyA,
    ReplyB,
}

fn build_app() -> WireframeApp {
    WireframeApp::default()
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let server = WireframeServer::new(build_app)
        .with_preamble::<()>()
        .with_preamble_decoder(
            |bytes: &[u8]| match bytes.first() {
                None => PreambleDecodeStep::<(), RejectReason>::NeedMore { additional: 1 },
                Some(0) => PreambleDecodeStep::Reject(RejectReason::NoReply),
                Some(1) => PreambleDecodeStep::Reject(RejectReason::ReplyA),
                Some(_) => PreambleDecodeStep::Reject(RejectReason::ReplyB),
            },
            |rejection: &PreambleRejection<RejectReason>, stream| {
                Box::pin(async move {
                    match rejection.reason() {
                        Some(RejectReason::ReplyA) => stream.write_all(b"A").await?,
                        Some(RejectReason::ReplyB) => stream.write_all(b"B").await?,
                        Some(RejectReason::NoReply) | None => {}
                    }
                    Ok::<_, io::Error>(())
                })
            },
        )
        .bind("127.0.0.1:0".parse()?)?;
    let address = server.local_addr().expect("bound server has an address");
    let shutdown = server.spawn().await?;

    for (input, expected) in [(0, &b""[..]), (1, &b"A"[..]), (2, &b"B"[..])] {
        let mut client = TcpStream::connect(address).await?;
        client.write_all(&[input]).await?;
        client.shutdown().await?;
        let mut reply = Vec::new();
        tokio::time::timeout(
            Duration::from_secs(2),
            client.read_to_end(&mut reply),
        )
        .await??;
        assert_eq!(reply, expected);
    }

    shutdown.stop();
    shutdown.drained().await?;
    Ok(())
}
```

### Using the preamble after the handshake

The server keeps a preamble that the success handler accepted, and gives it to
the connection that follows. Read it from the `ConnectionContext` passed to each
[protocol hook](#protocol-hooks), naming the type given to `with_preamble`:

<!-- tested-example: guide-server-preamble-context -->
```rust
use bytes::Bytes;
use wireframe::{
    app::WireframeApp,
    hooks::{ConnectionContext, WireframeProtocol},
    server::WireframeServer,
};

#[derive(bincode::Encode, bincode::BorrowDecode)]
struct Hello {
    version: u16,
}

struct Versioned;

impl WireframeProtocol for Versioned {
    type Frame = Bytes;
    type ProtocolError = ();

    fn before_send(&self, frame: &mut Bytes, context: &mut ConnectionContext) {
        // Each connection sees the preamble that its own peer sent.
        let is_modern = context
            .preamble::<Hello>()
            .is_some_and(|hello| hello.version >= 2);
        if is_modern {
            let mut stamped = frame.to_vec();
            stamped.push(0xff);
            *frame = Bytes::from(stamped);
        }
    }
}

fn main() -> wireframe::Result<()> {
    let app: WireframeApp = WireframeApp::new()?;
    let app = app.with_protocol(Versioned);
    let _server = WireframeServer::from_app(app).with_preamble::<Hello>();

    // A context that did not come from a server has no preamble.
    assert!(ConnectionContext::default().preamble::<Hello>().is_none());
    Ok(())
}
```

Keep these in mind:

- **The preamble belongs to one connection.** It never passes through global
  or task-local state, and it is dropped when that connection ends. A hook that
  clones the `ConnectionContext` and keeps the clone keeps the preamble alive
  until the last clone is dropped.
- **A rejected handshake keeps nothing.** A preamble that fails to decode, or
  that the success handler rejects, never reaches a context.
- **A handed-over connection keeps nothing either.** A connection that
  `on_preamble_decode_outcome` hands to a
  [raw phase](#handing-a-connection-to-a-raw-phase) never enters the
  application, so its preamble is dropped before the raw phase runs. Move what
  the raw phase needs into the hand-over closure.
- **`preamble` returns `None` for any other type**, and for a connection that a
  server did not accept, such as a stream passed to
  `PreparedApp::handle_connection_result`. Treat `None` as a configuration
  error wherever the protocol requires a preamble.
- **Handlers, middleware, and connection setup read it too.** They receive a
  [`ConnectionView`](#reading-connection-state-in-a-handler) instead of the
  context, and its `preamble::<P>()` returns the same value.
- **Wireframe does not interpret the value.** Any version, capability, or
  sub-protocol field is your own.

[ADR 029](adrs/adr-0029-carry-the-decoded-preamble-into-the-connection-context.md)
records the design.

## Connection lifecycle and state

### Setup and teardown

`on_connection_setup` runs once per connection and produces state, and
`on_connection_teardown` receives that state when the stream finishes. Setting
up changes the application's state type, and it resets any teardown hook, so
register setup first:

<!-- tested-example: guide-lifecycle-hooks -->
```rust
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use wireframe::{
    app::{Envelope, WireframeApp},
    serializer::BincodeSerializer,
};

struct Link {
    connected_at: std::time::Instant,
}

type LinkApp = WireframeApp<BincodeSerializer, Link, Envelope>;

fn build_app(closed: Arc<AtomicUsize>) -> wireframe::Result<LinkApp> {
    let app: WireframeApp = WireframeApp::new()?;
    app.on_connection_setup(|_| async {
        Link {
            connected_at: std::time::Instant::now(),
        }
    })?
    .on_connection_teardown(move |link: Link| {
        let closed = Arc::clone(&closed);
        async move {
            println!("connection lasted {:?}", link.connected_at.elapsed());
            closed.fetch_add(1, Ordering::Relaxed);
        }
    })
}

fn main() -> wireframe::Result<()> {
    let _app = build_app(Arc::new(AtomicUsize::new(0)))?;
    Ok(())
}
```

Teardown runs exactly once when both hooks are registered and setup has
produced state, whether the connection ended cleanly, with a decode, protocol,
or transport error, or because a handler panicked. The transport is released
first, so teardown may wait for the peer to notice. A handler panic is raised
again after teardown, so it is still logged and counted.

Stopping the server does not skip it: the connection notices the stop, ends the
way it would after any other error, and runs teardown. Some endings cannot run
it to completion: setup that failed or never finished, a connection future that
is dropped or aborted, a panic the connection runtime cannot recover, a
teardown callback that itself panics, which is not retried, and a build with
`panic = "abort"`. Put a resource that must be released after a dropped future
or an unrecovered panic behind a `Drop` guard. A `panic = "abort"` build runs
no destructors at all, so cleanup that must survive an abort needs something
outside the process, such as a supervisor or a lease on the external resource.

Setup runs once the connection is published, so its argument, a
`ConnectionView`, already carries the connection's `ConnectionId` and peer
address, and `SessionRegistry::get` finds the connection's push handle under
that identifier. The view lends no state during setup, because the value does
not exist until setup returns it.

Frames pushed from setup are held until the connection starts, because nothing
drains its queues before setup returns. A push within the configured capacity
is accepted and delivered once the connection starts. A push that finds the
queue full is refused at once: `push_high_priority` and `push_low_priority`
return `PushError::QueueFull` instead of waiting for room that only the end of
setup could make, and the refused frame is not queued. Any other task pushing
to the connection before its setup returns sees the same result. Once setup has
returned, a full queue is ordinary back-pressure again and an awaited push
waits. A non-blocking `try_push` reports a full queue during setup the same
way: with any policy, including `DropIfFull` or `WarnAndDropIfFull`, it returns
`PushError::QueueFull` instead of dropping or dead-lettering the frame, because
no drain is running to relieve the policy. The refused frame is neither queued
nor dead-lettered. Once setup has returned, a drop policy again reports
`Ok(())` for a full queue after dropping or dead-lettering the frame.

### Reading connection state in a handler

The application is prepared once and shared by every connection, so nothing a
route closure captures can belong to one connection. State that does — a login,
negotiated options, a transaction — is built by `on_connection_setup` and lent
to every handler on that connection through the `ConnectionView` it receives:

<!-- tested-example: guide-connection-state -->
```rust
use std::{
    net::SocketAddr,
    sync::{Arc, Mutex, PoisonError},
};

use wireframe::{
    app::{ConnectionView, Envelope, Handler, ResponseHandler, WireframeApp},
    response::Response,
    serializer::BincodeSerializer,
};

/// What one connection knows about itself.
struct Session {
    peer: Option<SocketAddr>,
    user: Mutex<Option<String>>,
}

type SessionApp = WireframeApp<BincodeSerializer, Session, Envelope>;

fn login() -> Handler<Envelope> {
    Arc::new(|request: &Envelope, connection| {
        Box::pin(async move {
            let Some(session) = connection.state::<Session>() else {
                return;
            };
            let user = String::from_utf8_lossy(request.payload_bytes()).into_owned();
            *session.user.lock().unwrap_or_else(PoisonError::into_inner) = Some(user);
        })
    })
}

fn whoami() -> ResponseHandler<Envelope> {
    Arc::new(|_request: &Envelope, connection| {
        Box::pin(async move {
            let user = connection
                .state::<Session>()
                .and_then(|session| session.user.lock().ok()?.clone());
            match user {
                Some(user) => Response::Single(Envelope::new(2, None, user.into_bytes())),
                // Not logged in on *this* connection, whatever others have done.
                None => Response::Empty,
            }
        })
    })
}

fn build_app() -> wireframe::Result<SessionApp> {
    let app: WireframeApp = WireframeApp::new()?;
    app.route(1, login())?
        .route_response(2, whoami())?
        .on_connection_setup(|connection: ConnectionView<'static>| async move {
            Session {
                peer: connection.peer_addr(),
                user: Mutex::new(None),
            }
        })?
        .on_connection_teardown(|session: Session| async move {
            println!("{:?} disconnected", session.peer);
        })
}

fn main() -> wireframe::Result<()> {
    let _app = build_app()?;
    Ok(())
}
```

The view offers four things:

- `connection_id()` is the identifier the connection is published under in the
  [session registry](#session-registry), which is how any task pushes to it.
- `peer_addr()` is the accepted socket's peer address. It is `None` for a
  stream you [drive yourself](#driving-accepted-streams-yourself).
- `preamble::<P>()` is the
  [preamble the server accepted](#using-the-preamble-after-the-handshake) for
  this connection. Setup can read it too, so a session can be built from the
  opening exchange.
- `state::<T>()` borrows the setup value. It returns `None` when no setup hook
  is registered or when the value is not a `T`.

The same view reaches every dispatch surface. A `streaming_route` handler takes
it as a third argument, and middleware reads it from the request with
`request.connection()`. Middleware that builds a new `ServiceRequest` instead
of editing the one it was given must carry the view across with
`.with_connection(request.connection().clone())`, or the handler behind it sees
a detached view.

Wireframe lends the value and nothing more:

- **The borrow is shared.** A streaming handler and the requests parked behind
  it can be live at once, so handlers receive `&T`. Use atomics, a `Mutex`, or
  a channel for anything a handler changes. For the same reason the setup value
  must be `Sync`.
- **The borrow ends with the handler.** It may be held across an `await`, but
  it cannot be moved into a spawned task. Store an `Arc` inside the value and
  clone it out for a producer that outlives the handler.
- **Teardown still receives the value, once.** No handler can hold the state
  when teardown runs, so teardown takes it by value. A handler that panics
  part-way through an update leaves it as it was at the panic.

To test a handler without a connection, build a view by hand with
`ConnectionView::detached().with_state(&session)`.

### Sharing state across connections

State that every connection shares needs no hook. Capture it when you build the
closure:

<!-- tested-example: guide-shared-state -->
```rust
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use wireframe::{
    app::{Envelope, Handler, WireframeApp},
    message::Message,
};

#[derive(bincode::Encode, bincode::BorrowDecode)]
struct Login {
    username: String,
}

fn build_app(logins: Arc<AtomicU64>) -> wireframe::Result<WireframeApp> {
    let handler: Handler<Envelope> = Arc::new(move |envelope: &Envelope, _| {
        let logins = Arc::clone(&logins);
        Box::pin(async move {
            let login = Login::from_bytes(envelope.payload_bytes()).map(|(login, _)| login);
            if let Ok(login) = login {
                let count = logins.fetch_add(1, Ordering::Relaxed) + 1;
                println!("{} is login {count}", login.username);
            }
        })
    });

    let app: WireframeApp = WireframeApp::new()?.route(1, handler)?;
    Ok(app)
}

fn main() -> wireframe::Result<()> {
    let _app = build_app(Arc::new(AtomicU64::new(0)))?;
    Ok(())
}
```

Handlers own their decoding. Use a shared function for validation, or
middleware on buffered routes. Buffered handlers receive an envelope. Streaming
handlers receive routing information and a body stream. Protocol hooks can
access the peer's address and the accepted preamble through `ConnectionContext`.

### Writing a response directly

`send_response` writes one encoded message to a stream, using the application's
serializer and a length-delimited frame. It lives on the `WireframeApp` builder
rather than on `PreparedApp`, so it is for code that manages its own stream,
not for handlers:

<!-- tested-example: guide-send-response -->
```rust
use tokio::io::{self, AsyncReadExt, AsyncWriteExt};
use wireframe::{
    app::{SendError, WireframeApp},
    message::Message,
};

#[derive(bincode::Encode, bincode::BorrowDecode, Debug, PartialEq)]
struct Ready {
    status: u8,
}

const LENGTH_PREFIX: usize = 4;

#[tokio::main]
async fn main() -> Result<(), SendError> {
    let app: WireframeApp = WireframeApp::default();
    let (mut client, mut server) = io::duplex(64);

    let ready = Ready { status: 1 };
    app.send_response(&mut server, &ready).await?;
    server.shutdown().await?;

    let mut buffer = Vec::new();
    client.read_to_end(&mut buffer).await?;
    let frame = buffer.get(LENGTH_PREFIX..).expect("a length-prefixed frame");
    let (decoded, _) = Ready::from_bytes(frame).expect("decode Ready");
    assert_eq!(decoded, ready);
    Ok(())
}
```

`send_response_framed` writes raw bytes to an existing `Framed` stream, and
`send_response_framed_with_codec` does so through `FrameCodec::wrap_payload`.
All three report failures through `SendError`, and all three bypass
`before_send`. The `Display` output of each variant begins with a stable prefix
you may match on: `serialization error:`, `I/O error:`, or `codec error:`. The
text after the prefix is not part of that contract.

### Driving accepted streams yourself

If you accept streams yourself rather than using `WireframeServer`, prepare the
application once and reuse it. Preparation consumes the builder and builds each
buffered route's middleware chain once. Register every route and middleware
before preparing:

<!-- tested-example: guide-prepared-app -->
```rust
use tokio::io::duplex;
use wireframe::app::{PreparedApp, WireframeApp};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let prepared: PreparedApp = WireframeApp::new()?.prepare().await?;
    let (client, server) = duplex(64);
    drop(client);
    prepared.handle_connection_result(server).await?;
    Ok(())
}
```

`prepare` returns `PrepareError` if a push-queue template has an unusable
capacity or rate, so the problem surfaces before any connection exists.
`handle_connection_result` returns stream and handler I/O errors, and
`handle_connection` logs them instead. Both need a serializer that is
`'static`. The older `WireframeApp::handle_connection` methods are deprecated
because they rebuild the chains for every connection.

## Native protocol adapters

The envelope path assumes a routable message with a serializer. Protocols whose
headers carry their own transaction or message types, and whose replies are
native frames, use `wireframe::adapter` instead. A `NativeApp` pairs three
pieces with the same `WireframeServer`, lifecycle and setup hooks as the
envelope path:

- a `NativeFraming` value, which builds a per-connection `NativeDecoder` and
  `NativeEncoder` and states the inbound and outbound byte caps;
- a `NativeAdapter`, whose `classify` turns one complete frame into actions
  (dispatch a request with an opaque reply context, send a control frame,
  close, or accept without output) and whose `complete` turns a handler
  completion into reply frames; `abandon` releases an unsettled context and
  cannot write output; and
- a `NativeHandler`, which receives the adapter's request type, the borrowed
  connection view and the local `OperationTicket`.

The driver enforces the byte caps, the per-frame action limit and the pending
operation limit. Bytes a decoder consumes into its own state count toward the
inbound cap of the frame in progress, and a stream that ends with a frame in
progress is malformed; a decoder may retain incomplete bytes, but cannot use
that to exceed the cap. The transaction or message identifiers stay in the
adapter's reply context unless the adapter puts them in its request type; the
handler never needs bincode traits, an `Envelope`, a numeric route or a cast to
an integer correlation value. A session fails closed with
`ResourceExhausted { kind: SessionGenerations }` when the process-wide ledger
generation space is exhausted. The shipped 21.1.1 driver is serial and interim:
it has no read timeout, inactivity deadline, push queue or concurrent
operations.

This Modbus TCP example supports one read of two holding registers at address
zero. It copies transaction and unit identifiers into the reply. The client
also checks that the example rejects a different quantity.

<!-- tested-example: guide-native-modbus -->
```rust
use std::{convert::Infallible, error::Error, future::Future};

use bytes::{BufMut, BytesMut};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use wireframe::{
    adapter::{
        AbandonCause, ActionSink, Decoded, Disposition, FrameLimits, NativeAdapter,
        NativeApp, NativeDecoder, NativeEncoder, NativeFraming, NativeHandler,
        NativeRequestContext, Operation, OutboundSink,
    },
    app::ConnectionView,
    server::WireframeServer,
};

#[derive(Debug)]
struct RequestFrame {
    transaction: u16,
    unit: u8,
    pdu: Vec<u8>,
}

struct ResponseFrame {
    transaction: u16,
    unit: u8,
    pdu: Vec<u8>,
}

#[derive(Clone, Copy)]
struct ModbusDecoder;

impl NativeDecoder for ModbusDecoder {
    type Frame = RequestFrame;
    type Error = std::io::Error;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Decoded<Self::Frame>, Self::Error> {
        if src.len() < 6 {
            return Ok(Decoded::NeedMoreBytes);
        }
        let transaction = u16::from_be_bytes([src[0], src[1]]);
        let protocol = u16::from_be_bytes([src[2], src[3]]);
        let length = usize::from(u16::from_be_bytes([src[4], src[5]]));
        if protocol != 0 || !(2..=254).contains(&length) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "invalid Modbus header",
            ));
        }
        let total = 6 + length;
        if src.len() < total {
            return Ok(Decoded::NeedMoreBytes);
        }
        let frame = src.split_to(total);
        Ok(Decoded::Frame(RequestFrame {
            transaction,
            unit: frame[6],
            pdu: frame[7..].to_vec(),
        }))
    }
}

#[derive(Clone, Copy)]
struct ModbusEncoder;

impl NativeEncoder for ModbusEncoder {
    type Frame = ResponseFrame;
    type Error = Infallible;

    fn encode(&mut self, frame: ResponseFrame, dst: &mut BytesMut) -> Result<(), Infallible> {
        dst.put_u16(frame.transaction);
        dst.put_u16(0);
        dst.put_u16(u16::try_from(1 + frame.pdu.len()).unwrap_or(u16::MAX));
        dst.put_u8(frame.unit);
        dst.put_slice(&frame.pdu);
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct ModbusFraming;

impl NativeFraming for ModbusFraming {
    type Inbound = RequestFrame;
    type Outbound = ResponseFrame;
    type Decoder = ModbusDecoder;
    type Encoder = ModbusEncoder;

    fn decoder(&self) -> ModbusDecoder { ModbusDecoder }
    fn encoder(&self) -> ModbusEncoder { ModbusEncoder }
    fn limits(&self) -> FrameLimits { FrameLimits::default() }
}

struct Request {
    unit: u8,
    pdu: Vec<u8>,
}

struct Completion {
    unit: u8,
    pdu: Vec<u8>,
}

struct ReplyContext {
    transaction: u16,
}

struct Handler;

impl NativeHandler<ModbusAdapter> for Handler {
    fn handle(
        &self,
        request: Request,
        _context: NativeRequestContext<'_>,
    ) -> impl Future<Output = Completion> + Send {
        let pdu = match request.pdu.as_slice() {
            [0x03, 0, 0, 0, 2] => vec![0x03, 4, 0, 0, 0, 0],
            [0x03, ..] => vec![0x83, 0x03],
            [function, ..] => vec![*function | 0x80, 0x01],
            [] => vec![0x80, 0x03],
        };
        async move { Completion { unit: request.unit, pdu } }
    }
}

struct ModbusAdapter;

impl NativeAdapter for ModbusAdapter {
    type Inbound = RequestFrame;
    type Outbound = ResponseFrame;
    type Request = Request;
    type Completion = Completion;
    type ReplyContext = ReplyContext;
    type State = ();
    type Error = Infallible;

    fn open(&self, _connection: &ConnectionView<'_>) {}

    fn classify(
        &self,
        _state: &mut (),
        frame: RequestFrame,
        actions: &mut ActionSink<'_, Self>,
    ) -> Result<(), Infallible> {
        actions.dispatch(
            Request { unit: frame.unit, pdu: frame.pdu },
            ReplyContext { transaction: frame.transaction },
        );
        Ok(())
    }

    fn complete(
        &self,
        _state: &mut (),
        operation: Operation<ReplyContext>,
        completion: Completion,
        out: &mut OutboundSink<'_, ResponseFrame>,
    ) -> Result<Disposition, Infallible> {
        let (_, context) = operation.into_parts();
        out.send(ResponseFrame {
            transaction: context.transaction,
            unit: completion.unit,
            pdu: completion.pdu,
        });
        Ok(Disposition::Continue)
    }

    fn abandon(&self, _state: &mut (), _operation: Operation<ReplyContext>, _cause: AbandonCause) {}
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let app = NativeApp::new(ModbusAdapter, ModbusFraming, Handler);
    let server = WireframeServer::new(move || app.clone()).bind("127.0.0.1:0".parse()?)?;
    let address = server.local_addr().ok_or("a bound server has an address")?;
    let shutdown = server.spawn().await?;

    let mut stream = TcpStream::connect(address).await?;
    stream.write_all(&[0, 1, 0, 0, 0, 6, 0x11, 3, 0, 0, 0, 2]).await?;
    let mut reply = [0_u8; 13];
    stream.read_exact(&mut reply).await?;
    assert_eq!(reply, [0, 1, 0, 0, 0, 7, 0x11, 3, 4, 0, 0, 0, 0]);

    // This example supports only the two-register read at address zero.
    stream.write_all(&[0, 2, 0, 0, 0, 6, 0x11, 3, 0, 0, 0, 1]).await?;
    let mut exception = [0_u8; 9];
    stream.read_exact(&mut exception).await?;
    assert_eq!(exception, [0, 2, 0, 0, 0, 3, 0x11, 0x83, 3]);

    shutdown.stop();
    shutdown.drained().await?;
    Ok(())
}
```

The
[wireframe-toys crate](https://github.com/leynos/wireframe/tree/main/crates/wireframe-toys)
contains the complete Modbus TCP and Hotline toys, the handshake preamble and
all fixtures. Both binaries report a failure to register the Ctrl-C listener.
The Hotline encoder rejects reply and notification payloads shorter than the
two-byte field count before writing any bytes.

The setup hook works exactly as it does for `WireframeApp`: a present
`RegisterBank` lent through `NativeApp::on_connection_setup` is available from
`context.connection().state::<RegisterBank>()`.

## Large messages

Wireframe has two separate mechanisms, and they are easy to confuse:

- **Fragmentation** is transport-level. Wireframe splits an envelope that will
  not fit in a frame, using its own `FRAG` format, and rejoins it at the other
  end. Both ends enable it (or speak the same format).
- **Message assembly** is protocol-level. Your protocol already defines first
  and continuation frames, and you teach Wireframe to parse them.

### Fragmentation

Fragmentation is off by default. Turn it on with `enable_fragmentation()`,
which derives limits from the frame budget, or supply a `FragmentationConfig`:

<!-- tested-example: guide-fragmentation-config -->
```rust
use std::{num::NonZeroUsize, sync::Arc, time::Duration};

use wireframe::{
    app::{Envelope, Handler, WireframeApp},
    fragment::FragmentationConfig,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = FragmentationConfig::for_frame_budget(
        1024,
        NonZeroUsize::new(16 * 1024).expect("non-zero"),
        Duration::from_secs(30),
    )
    .expect("the frame budget has room for fragments");

    let handler: Handler<Envelope> = Arc::new(|_: &Envelope, _| Box::pin(async {}));
    let _app: WireframeApp = WireframeApp::new()?
        .fragmentation(Some(config))
        .route(42, handler)?;
    Ok(())
}
```

Payloads larger than `fragment_payload_cap` (the frame budget less some
overhead) are split into fragments. The reassembler rebuilds the payload before
the message assembler sees it. Four limits protect the reassembling side:

- `max_message_size` caps the reassembled payload. Exceeding it counts as a
  deserialization failure.
- `reassembly_timeout` evicts stale partial messages. Expiry compares the age
  of the first fragment against the timeout, so a continuation does not extend
  a series' deadline.
- `max_concurrent_partials` limits incomplete messages per connection.
- `max_buffered_bytes` caps their total size. It counts retained payload bytes
  only: per-partial metadata, spare buffer capacity, and any minimum per-entry
  charge are excluded. The count is the logical payload length, not the
  capacity of the backing `Vec`, allocator overhead, or bytes retained after a
  partial leaves the map. An aggregate total that `usize` cannot represent is
  rejected rather than saturated: the error reports `attempted: usize::MAX`
  and, when no cap is configured, `limit: NonZeroUsize::MAX`. The
  concurrent-partial cap is what bounds empty or tiny incomplete series that
  the byte cap would admit cheaply.

Exceeding either of the last two closes the connection immediately.
`for_frame_budget` sets them to `min(frame_budget, 64)` partial messages and
the larger of `frame_budget × 64` and `max_message_size` bytes. Call
`fragmentation(None)` to disable fragmentation again, for example when a
gateway handles it upstream.

`WireframeClient` has the same fragmentation layer, opt-in through its builder.
With `enable_fragmentation` or an explicit `fragmentation(Some(config))`, an
oversized request is split before it is written and an oversized reply is
rejoined before `call`, `receive`, or a `ResponseStream` yields its message.
The client applies the same `max_message_size`, `reassembly_timeout`,
`max_concurrent_partials`, and `max_buffered_bytes` bounds as the server. A
partial that expires is reported as `ClientError::AssemblyTimeout`; a reply
that violates an ordering or size invariant is reported as
`ClientError::FragmentReassembly`. A timed-out connection must not be reused,
because frames that belonged to the abandoned assembly may still arrive. The
`FRAG` marker is reserved while fragmentation is enabled: a payload that begins
with a valid fragment header is treated as a transport fragment, exactly as on
the server, so a protocol that can produce that prefix must escape or avoid it.
Both layers operate on server-compatible `Envelope` values, so the client's
serializer must be able to encode and decode an `Envelope`:

<!-- tested-example: guide-client-fragmentation -->
```rust,no_run
use std::{num::NonZeroUsize, time::Duration};

use wireframe::{client::WireframeClient, fragment::FragmentationConfig};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = FragmentationConfig::for_frame_budget(
        1024,
        NonZeroUsize::new(64 * 1024).ok_or("non-zero message size")?,
        Duration::from_secs(30),
    )
    .ok_or("the frame budget has room for fragments")?;

    let mut client = WireframeClient::builder()
        .fragmentation(Some(config))
        .connect("127.0.0.1:7878".parse()?)
        .await?;

    let request = wireframe::app::Envelope::new(1, None, vec![0_u8; 4096]);
    let _reply: wireframe::app::Envelope = client.call_correlated(request).await?;
    Ok(())
}
```

Enabling fragmentation on the client requires envelope-shaped messages on the
wire, which is what a `WireframeApp` server already expects. A client that
changes the serializer after enabling fragmentation clears the layer; install
the layer after the serializer.

To work with fragments directly, `Fragmenter` splits and `Reassembler` rejoins:

<!-- tested-example: guide-fragmenter -->
```rust
use std::{num::NonZeroUsize, time::Duration};

use wireframe::fragment::{FragmentHeader, FragmentIndex, Fragmenter, MessageId, Reassembler};

let fragmenter = Fragmenter::new(NonZeroUsize::new(512).expect("non-zero"));
let batch = fragmenter.fragment_bytes([7_u8; 1400]).expect("fragment");
assert_eq!(batch.len(), 3);
assert!(batch.fragments().last().expect("a fragment").header().is_last_fragment());

let limit = NonZeroUsize::new(4096).expect("non-zero");
let mut reassembler = Reassembler::new(limit, Duration::from_secs(30), None, None);
let id = MessageId::new(9);

let first = FragmentHeader::new(id, FragmentIndex::zero(), false);
assert!(reassembler.push(first, [1_u8; 8]).expect("accepted").is_none());

let last = FragmentHeader::new(id, FragmentIndex::new(1), true);
let whole = reassembler
    .push(last, [2_u8; 8])
    .expect("accepted")
    .expect("the final fragment completes the message");
assert_eq!(whole.payload().len(), 16);
```

An empty input produces one final fragment with an empty payload, so a batch is
never empty. `purge_expired` clears stale partial messages from a standalone
`Reassembler`.

### Message assembly

If your protocol has its own multi-frame format, implement `MessageAssembler`
to parse each frame's header. Once configured, it must parse every inbound
payload, including single-frame messages, and it runs after any fragment
reassembly:

<!-- tested-example: guide-message-assembler -->
```rust
use wireframe::{
    app::WireframeApp,
    message_assembler::{FirstFrameHeader, FrameHeader, MessageAssembler, MessageKey, ParsedFrameHeader},
};

struct DemoAssembler;

impl MessageAssembler for DemoAssembler {
    fn parse_frame_header(&self, _payload: &[u8]) -> Result<ParsedFrameHeader, std::io::Error> {
        Ok(ParsedFrameHeader::new(
            FrameHeader::First(FirstFrameHeader {
                message_key: MessageKey(1),
                metadata_len: 0,
                body_len: 0,
                total_body_len: None,
                is_last: true,
            }),
            0,
        ))
    }
}

let app: WireframeApp = WireframeApp::new().expect("builder");
let app = app.with_message_assembler(DemoAssembler);
assert!(app.message_assembler().is_some());
```

`message_assembler` lends you the assembler, and the application keeps
ownership of it. To share one with code that outlives the application, keep it
in an `Arc` of your own, and install a small type that forwards to it.

The same assembler can be installed on the client builder with
`with_message_assembler`. The client applies it to every inbound frame after
any transport reassembly, using the server's size and timeout bounds, and
reports an expired partial as `ClientError::AssemblyTimeout`. An installed
assembler sees every inbound frame, including a streaming response's
terminator, so its parser must accept each frame shape the peer may send.

On a buffered route, incomplete messages stay buffered per `MessageKey` until
they complete or time out. A completed message's `Envelope` payload holds the
metadata followed by the body, with no marker between them. A
[streaming route](#streaming-request-body-consumption) receives these
separately, and can read the body as its frames arrive. Parsing and ordering
failures count towards the deserialization failure limit.

To use the state machine directly, `MessageAssemblyState` handles interleaved
messages:

<!-- tested-example: guide-message-assembly-state -->
```rust
use std::{num::NonZeroUsize, time::Duration};

use wireframe::message_assembler::{
    ContinuationFrameHeader,
    EnvelopeId,
    EnvelopeRouting,
    FirstFrameHeader,
    FirstFrameInput,
    FrameSequence,
    MessageAssemblyState,
    MessageKey,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut state = MessageAssemblyState::new(
        NonZeroUsize::new(1_048_576).expect("non-zero"),
        Duration::from_secs(30),
    );

    // The first frame of message 1.
    let first_one = FirstFrameHeader {
        message_key: MessageKey(1),
        metadata_len: 0,
        body_len: 5,
        total_body_len: Some(15),
        is_last: false,
    };
    let routing = EnvelopeRouting {
        envelope_id: EnvelopeId(1),
        correlation_id: None,
    };
    state.accept_first_frame(FirstFrameInput::new(&first_one, routing, vec![], b"hello")?)?;

    // The first frame of message 2 arrives in between.
    let first_two = FirstFrameHeader {
        message_key: MessageKey(2),
        metadata_len: 0,
        body_len: 5,
        total_body_len: None,
        is_last: false,
    };
    let routing = EnvelopeRouting {
        envelope_id: EnvelopeId(2),
        correlation_id: None,
    };
    state.accept_first_frame(FirstFrameInput::new(&first_two, routing, vec![], b"world")?)?;

    // A continuation completes message 1.
    let last_one = ContinuationFrameHeader {
        message_key: MessageKey(1),
        sequence: Some(FrameSequence(1)),
        body_len: 10,
        is_last: true,
    };
    let message = state
        .accept_continuation_frame(&last_one, b" completed")?
        .expect("message 1 is complete");
    assert_eq!(message.body(), b"hello completed");
    Ok(())
}
```

`MessageSeries` validates the order of one message's frames when your protocol
supplies sequence numbers:

<!-- tested-example: guide-message-series -->
```rust
use wireframe::message_assembler::{
    ContinuationFrameHeader,
    FirstFrameHeader,
    FrameSequence,
    MessageKey,
    MessageSeries,
    MessageSeriesError,
    MessageSeriesStatus,
};

fn continuation(sequence: u32, is_last: bool) -> ContinuationFrameHeader {
    ContinuationFrameHeader {
        message_key: MessageKey(1),
        sequence: Some(FrameSequence(sequence)),
        body_len: 5,
        is_last,
    }
}

let first = FirstFrameHeader {
    message_key: MessageKey(1),
    metadata_len: 0,
    body_len: 10,
    total_body_len: None,
    is_last: false,
};
let mut series = MessageSeries::from_first_frame(&first);

assert_eq!(series.accept_continuation(&continuation(1, false)), Ok(MessageSeriesStatus::Incomplete));
assert!(matches!(
    series.accept_continuation(&continuation(3, false)),
    Err(MessageSeriesError::SequenceMismatch { .. })
));
assert_eq!(series.accept_continuation(&continuation(2, false)), Ok(MessageSeriesStatus::Incomplete));
assert!(matches!(
    series.accept_continuation(&continuation(1, false)),
    Err(MessageSeriesError::DuplicateFrame { .. })
));
assert_eq!(series.accept_continuation(&continuation(3, true)), Ok(MessageSeriesStatus::Complete));
assert!(matches!(
    series.accept_continuation(&continuation(4, false)),
    Err(MessageSeriesError::SeriesComplete)
));
```

The first sequenced frame sets the baseline at any value, so a gap before it
goes undetected. Once a series is tracking sequences, an unsequenced frame is
rejected with `MissingSequence`. Other errors include `KeyMismatch` and
`SequenceOverflow`. Protocols that supply no sequence numbers skip these order
checks.

#### Declared total body length

`FirstFrameHeader::total_body_len` is binding, not a hint. If you set it, the
assembler enforces it:

- `DeclaredTotalTooSmall`: a first frame carries more body than it declares.
- `DeclaredTotalExceeded`: a continuation would pass the total, and is rejected
  before its bytes are buffered.
- `DeclaredTotalMismatch`: the completed body is not the declared length.

A rejected continuation or completion removes its partial assembly. Buffered
routes reject the message before dispatch. A live streaming handler may have
read earlier chunks before the mismatch terminates the body. Delivery of the
terminal error can time out or find the receiver gone.

An exact total helps reject an oversized message early. Leaving the field as
`None` opts out of the equality check. The metadata-inclusive size cap still
applies. On a continuation that exceeds both the cap and the declared total,
`MessageTooLarge` takes precedence over `DeclaredTotalExceeded`. The decision
is recorded in
[ADR 015](adrs/adr-0015-declared-total-body-length-is-authoritative.md).

### Streaming request body consumption

Register a message ID with `WireframeApp::streaming_route` to handle large
requests as their frames arrive. The server creates the body channel and hands
the handler `RequestParts`, a `RequestBodyStream`, and the connection's
[`ConnectionView`](#reading-connection-state-in-a-handler). Install a
[`MessageAssembler`](#message-assembly) for the protocol's multi-frame
requests. With no assembler, the envelope payload arrives as one chunk and the
metadata is empty.

This handler consumes the body and withholds a reply if it receives an error.
It uses `futures::StreamExt` from the `futures` crate. Applications that
acknowledge complete uploads should verify the expected length or content
according to their protocol before replying.

<!-- tested-example: guide-streaming-request-handler -->
```rust
use std::sync::Arc;

use bytes::Bytes;
use futures::StreamExt;
use wireframe::app::{StreamingHandler, WireframeApp};

const UPLOAD: u32 = 42;

fn upload_handler() -> StreamingHandler {
    Arc::new(|parts, mut body, _| {
        Box::pin(async move {
            while let Some(chunk) = body.next().await {
                match chunk {
                    Ok(bytes) => log::debug!("request {}: {} bytes", parts.id(), bytes.len()),
                    Err(error) => {
                        log::warn!("request {} failed: {error}", parts.id());
                        return None;
                    }
                }
            }
            Some(Bytes::from_static(b"accepted"))
        })
    })
}

fn main() -> wireframe::Result<()> {
    let _app: WireframeApp = WireframeApp::new()?.streaming_route(UPLOAD, upload_handler())?;
    Ok(())
}
```

`RequestParts` carries the message ID, optional correlation ID and
protocol-defined metadata. The handler returns `Option<Bytes>`. A payload
becomes a reply with the request's message and correlation IDs and goes through
the ordinary outbound frame pipeline. `None` sends no reply. Streaming routes
bypass middleware, so put any authentication or validation the route needs in
the handler.

Only one body streams at a time on each connection. Messages that complete
while it is live wait in completion order. A waiting streaming request is
assembled and later delivered as a single chunk. The per-connection queue holds
up to 64 completed messages. A further completion while it is full ends the
connection with `InvalidData`.

The buffered [fallback handler](#fallback-handlers) never receives a streaming
request body: only an identifier registered with `streaming_route` opens a body
stream, and its message goes to that handler. An identifier with no route is
classified as buffered, so it can reach the fallback once its message
completes. The defensive refusal of a streaming message that finds no handler
is unchanged, and the internal streaming fallback that assembles a completed
message for an existing streaming route is a separate mechanism.

Before each chunk is delivered, assembly checks sequence, message size and any
declared body total. A duplicate or a gap leaves the partial assembly available
for recovery. The runtime attempts to deliver `InvalidData` for a terminal
mismatch, `TimedOut` for expiry or a 30-second chunk admission stall,
`UnexpectedEof` for a peer close mid-body, and the decoder's error kind for a
decode failure. If error delivery times out or the receiver is gone, the
runtime logs the outcome. Dropping the stream early causes the remaining frames
to be validated and discarded, preserving framing for later requests. Exceeding
the connection's hard memory cap closes it and drops the handler.

Queued chunks count towards the connection's memory budgets. When the budget or
channel capacity holds up a chunk, the connection pauses reads so pressure
reaches the peer. A chunk can enter an empty queue even if it exceeds the byte
budget, so the consumer can make progress. The hard-cap check still applies
after admission. See [streaming body metrics](#streaming-body-metrics) to
diagnose slow uploads.

Use `RequestBodyReader` when a parser expects `AsyncRead`. Code that owns both
the sender and receiver can also create a bounded `body_channel` directly:

<!-- tested-example: guide-request-body -->
```rust
use bytes::Bytes;
use tokio::io::AsyncReadExt;
use wireframe::request::{RequestBodyReader, RequestParts, body_channel};

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let parts = RequestParts::new(42, Some(123), vec![0x01, 0x02]);
    assert_eq!(parts.id(), 42);
    assert_eq!(parts.correlation_id(), Some(123));
    assert_eq!(parts.metadata(), &[0x01, 0x02]);

    let (sender, stream) = body_channel(8);
    tokio::spawn(async move {
        for chunk in [&b"hello "[..], &b"world"[..]] {
            if sender.send(Ok(Bytes::from_static(chunk))).await.is_err() {
                return;
            }
        }
    });

    let mut reader = RequestBodyReader::new(stream);
    let mut body = Vec::new();
    reader.read_to_end(&mut body).await?;
    assert_eq!(body, b"hello world");
    Ok(())
}
```

See [ADR 002](adrs/adr-0002-streaming-requests-and-shared-message-assembly.md)
for the body types and
[ADR 018](adrs/adr-0018-streaming-request-body-dispatch.md) for how the runtime
dispatches them.

### Per-connection memory budgets

`MemoryBudgets` caps inbound buffering per connection:

<!-- tested-example: guide-memory-budgets -->
```rust
use std::num::NonZeroUsize;

use wireframe::app::{BudgetBytes, MemoryBudgets, WireframeApp};

let bytes = |count: usize| BudgetBytes::new(NonZeroUsize::new(count).expect("non-zero"));
let budgets = MemoryBudgets::new(bytes(16 * 1024), bytes(64 * 1024), bytes(48 * 1024));

let _app: WireframeApp = WireframeApp::new()
    .expect("builder")
    .memory_budgets(budgets);
```

The arguments are bytes per message, per connection, and in flight. Without an
explicit call, Wireframe derives them from `buffer_capacity`, as Table 4 shows.
An explicit [assembly size cap](#assembly-size-cap-and-expiry) raises the
derived values where they would otherwise contradict it.

| Budget                 | Derived value       | With a 1024-byte frame |
| ---------------------- | ------------------- | ---------------------- |
| `bytes_per_message`    | `frame_budget × 16` | 16 KiB                 |
| `bytes_per_connection` | `frame_budget × 64` | 64 KiB                 |
| `bytes_in_flight`      | `frame_budget × 64` | 64 KiB                 |

_Table 4: Default memory budgets._

The budgets protect a connection in three stages. The first applies only with a
`MessageAssembler`. Read pacing and the hard cap count partial fragments,
buffered assemblies, queued body bytes and completed messages waiting behind a
live streaming body.

1. **Per-frame rejection.** A frame that would exceed the connection or
   in-flight budget is rejected, its partial assembly is freed, and the failure
   counts as a deserialization failure. The effective per-message limit is the
   smaller of `max_message_size` and `bytes_per_message`. A buffered
   single-frame message that dispatches immediately retains no partial assembly.
2. **Read pacing.** At 80% of the smaller aggregate cap, the connection pauses
   briefly before reading the next frame, passing back-pressure to the sender.
3. **Hard cap.** Above 100% of that cap, the connection closes with
   `InvalidData`. The total can exceed the cap even when each contributing
   layer stays within its own limit.

The per-message limit counts first-frame metadata plus the accumulated body
across all frames. On the first frame, a larger `total_body_len` declaration
takes the place of the actual body length in that calculation. The runtime
validates the declaration first. A contradiction reports
`DeclaredTotalTooSmall` or `DeclaredTotalMismatch` even when the frame also
exceeds the cap. Once the declaration is valid, the runtime rejects an
oversized first frame with `MessageTooLarge` before buffering it. The cap also
applies to every continuation. The per-message check uses checked arithmetic:
equality with the cap is admitted, and a size that `usize` cannot represent is
rejected as `usize::MAX`.

Each buffered partial is also charged a fixed
`MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES` (64 bytes) against the aggregate
budgets, so an assembly that retains no payload is not free. The charge counts
towards per-frame admission and pressure; `total_buffered_bytes` still reports
exact payload bytes, and `total_charged_bytes` reports the budget figure.
Streaming partials carry no entry charge, though their body chunks are metered
through the connection queue.

The aggregate check uses the same checked arithmetic. A charged total exactly
equal to a limit is admitted, and one byte beyond it is rejected. A total that
`usize` cannot represent is rejected with `attempted` set to `usize::MAX`, even
when a limit is `NonZeroUsize::MAX` or no aggregate budget is configured. When
both budgets apply, the connection budget is reported first. A refused first
frame admits nothing, while a refused continuation frees its partial assembly.
Admission sweeps expired assemblies before it decides, so a refusal preserves
the post-sweep state. The figures are logical payload lengths, not the capacity
of the backing buffers, allocator overhead, or bytes retained after an assembly
closes. See [ADR 021](adrs/adr-0021-bound-concurrent-message-assemblies.md).

#### Assembly size cap and expiry

A protocol with small wire frames and large logical messages needs limits that
follow the message, not the frame. `MessageAssemblyConfig` sets them for an
installed `MessageAssembler`, whether or not fragmentation is enabled:

<!-- tested-example: guide-message-assembly-config -->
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

The example omits the assembler itself: the limits take effect once you install
one with `with_message_assembler`, as shown above. Here a 32 KiB frame then
carries messages of up to 1 MiB, and `buffer_capacity` keeps describing the
frame: raising the assembly cap does not grow the read buffer. A setting you
leave unset keeps its derived value, so each limit is the first of:

- your explicit setting: `with_max_message_size` or `with_expiry`;
- with fragmentation enabled, its `max_message_size` or `reassembly_timeout`;
  and
- otherwise, thirty seconds, and sixteen times the frame size after it is
  clamped to the 16 MiB maximum.

The size cap interacts with the memory budgets in two ways:

- Without a `memory_budgets` call, a cap above `frame size × 16` raises the
  derived `bytes_per_message` to the cap, and raises `bytes_per_connection` and
  `bytes_in_flight` to four times the cap when that exceeds their derived
  values. A smaller cap leaves the derived budgets alone.
- With a `memory_budgets` call, your budgets apply as written, and the
  effective per-message limit is the smaller of the cap and
  `bytes_per_message`. Set both when you want a large message cap with tight
  aggregate bounds.

The expiry is the age of a message measured from its first frame, not the gap
since its latest one. It cannot be disabled: `with_expiry` clamps the value
between `MIN_MESSAGE_ASSEMBLY_EXPIRY` (1 ms) and `MAX_MESSAGE_ASSEMBLY_EXPIRY`
(24 hours). A partial message holds its bytes and one concurrent-assembly slot
until it completes or expires, so an unbounded expiry would let a stalled peer
hold both for as long as the connection stays open. If your protocol defines no
deadline, choose a generous one. The clamp applies to the explicit setting
only: an expiry inherited from a fragmentation `reassembly_timeout` is used as
written, as it was before.

An expired partial message is dropped, and the loop attempts to fail a
streaming handler waiting on one with a timeout error; delivery can fail, for
example when the handler has already finished. Each eviction also increments
`wireframe_message_assemblies_expired_total`, described under
[metrics](#metrics). The connection waits no later than the earliest live
assembly deadline, and the loop sweeps expired assemblies whenever it regains
control, so a stalled partial is evicted at its expiry even when
`read_timeout_ms` is longer. The sweep waits while a reply-producing action is
in flight — a buffered handler still running, or a reply being written to a
peer that is not reading — because the action owns the assembly state until it
settles. A reply write is bounded by shutdown and, once the peer is
unobservable, by the peer-close grace.

`message_assembly` replaces the whole configuration, including a cap set
earlier through `max_concurrent_assemblies`. To keep all three limits in one
value, set the concurrent cap on the configuration too, with its own
`with_max_concurrent_assemblies`; that method changes only the concurrent cap.
The settings affect inbound assembly only. A reply larger than one frame still
needs your protocol's framing or fragmentation. See
[ADR 026](adrs/adr-0026-configure-message-assembly-independently-of-fragmentation.md)
for the reasoning.

#### Concurrent assembly cap

The number of assemblies in flight at once is capped as well as their bytes.
The server path defaults to 64 concurrent assemblies per connection. Override
it on the builder:

<!-- tested-example: guide-max-concurrent-assemblies -->
```rust,no_run
use std::num::NonZeroUsize;

use wireframe::{app::WireframeApp, serializer::BincodeSerializer};

let cap = NonZeroUsize::new(8).expect("non-zero");
let _app = WireframeApp::<BincodeSerializer>::new()
    .expect("builder")
    .max_concurrent_assemblies(cap);
```

`NonZeroUsize::MAX` is effectively unbounded. A first frame that would start
more than the cap allows is rejected with
`MessageAssemblyError::TooManyConcurrentAssemblies`, which carries the key, the
attempted count, and the limit. The rejection follows the inbound
deserialization-failure policy. Duplicate keys report `DuplicateFirstFrame`
before the cap is consulted, single-frame messages bypass the cap because they
never buffer, and continuations for an admitted key are unaffected.

Directly constructed `MessageAssemblyState` values remain uncapped. Opt in with
the chained state method:

<!-- tested-example: guide-state-max-concurrent-assemblies -->
```rust
use std::{num::NonZeroUsize, time::Duration};

use wireframe::message_assembler::MessageAssemblyState;

let state = MessageAssemblyState::new(
    NonZeroUsize::new(1_048_576).expect("message size must be non-zero"),
    Duration::from_secs(30),
)
.with_max_concurrent_assemblies(Some(NonZeroUsize::new(8).expect("cap must be non-zero")));
let _ = state;
```

An assembly expires once the time elapsed since its first frame is at least the
configured timeout; `purge_expired` reads the current clock and
`purge_expired_at` takes an explicit reading. Expired entries release their
payload and per-entry charge, and their keys may be reused immediately. Both
methods return `PurgedAssemblies`, which reports evicted buffered keys and
streaming identities separately. Admission also enforces the timeout, and a
streaming identity it evicts is returned by the next purge, so a waiting body
consumer is told exactly once.

## Protocol hooks

`WireframeProtocol` gathers callbacks for a protocol. Install an implementation
with `with_protocol`, after any `with_codec` call. Its frame type must be the
codec's frame, which is `Bytes` for the default codec. Its `ProtocolError` is
`()` when the protocol has no [typed errors](#typed-protocol-errors). Otherwise
it may be any `'static` type, though only a `Debug + Send + Sync + 'static` one
can be raised by a handler:

<!-- tested-example: guide-protocol-hooks -->
```rust
use bytes::{Bytes, BytesMut};
use wireframe::{
    app::WireframeApp,
    hooks::{ConnectionContext, WireframeProtocol},
};

struct Stamped;

impl WireframeProtocol for Stamped {
    type Frame = Bytes;
    type ProtocolError = ();

    fn before_send(&self, frame: &mut Bytes, _context: &mut ConnectionContext) {
        let mut stamped = BytesMut::from(frame.as_ref());
        stamped.extend_from_slice(b"!");
        *frame = stamped.freeze();
    }
}

let app: WireframeApp = WireframeApp::new().expect("builder");
let _app = app.with_protocol(Stamped);
```

Every hook has a default that does nothing, so implement only what you need.
Table 5 shows when the server calls each one.

| Hook                    | When it runs on a server connection                                                                   |
| ----------------------- | ----------------------------------------------------------------------------------------------------- |
| `on_connection_setup`   | Once, before the first frame is read, with a `PushHandle` for this connection.                        |
| `before_send`           | Once for every outbound frame: replies and their fragments, streamed frames, terminators, and pushes. |
| `on_command_end`        | After a completed reply's final frame is written, including ordinary `route` replies.                 |
| `stream_end_frame`      | To build the frame that ends a streamed or multi-packet reply.                                        |
| `handle_error`          | When a streamed reply yields a protocol error; the connection then closes without a terminator.       |
| `on_eof`                | When the peer vanishes part-way through a frame.                                                      |
| `on_inactivity_expired` | When the connection's [inactivity deadline](#closing-idle-connections) expires.                       |

_Table 5: Protocol hooks and when they run._

`before_send` sees the frame after the codec has wrapped it and just before it
is encoded. Whatever it writes must still fit `max_frame_length`. The default
codec rejects an oversized frame, which fails the send and ends the connection,
whereas a custom codec must enforce the limit itself. The
[direct response helpers](#writing-a-response-directly) bypass it.

`ConnectionContext` belongs to one connection, and offers its
`connection_id()`, its `peer_addr()`, the handle to its
[inactivity deadline](#closing-idle-connections), and the
[preamble the server accepted](#using-the-preamble-after-the-handshake). It
does not carry the value the setup hook returns: that is lent to
[handlers and middleware](#reading-connection-state-in-a-handler), which read
the same identifier from their `ConnectionView`. State held inside a
`WireframeProtocol` value is shared by every connection, so a hook keys
anything it keeps per connection by the identifier.

**`on_command_end` is not a cleanup guarantee.** It does not run for a reply
that was cancelled, or whose terminator could not be written. Use connection
teardown for what must happen on close.

To supply callbacks without a whole protocol, when driving a
[`ConnectionActor`](#the-connection-actor) yourself, fill in
`CustomProtocolHooks` and convert it with `.into()`. `ProtocolHooks` is an enum
of `None`, `Protocol`, and `Custom`.

### Typed protocol errors

A streamed reply fails by yielding `WireframeError::Protocol`. Declare the
error as the protocol's `ProtocolError`, register the handler that raises it
with `route_fallible_response`, and `handle_error` receives the value:

<!-- tested-example: guide-typed-protocol-error -->
```rust
use std::sync::Arc;

use bytes::Bytes;
use wireframe::{
    WireframeError,
    app::{Envelope, ResponseHandler, WireframeApp},
    hooks::{ConnectionContext, WireframeProtocol},
    response::{FrameStream, Response},
};

const ROWS: u32 = 1;

#[derive(Debug)]
enum QueryError {
    Cancelled,
    RowTooLarge { bytes: usize },
}

struct Queries;

impl WireframeProtocol for Queries {
    type Frame = Bytes;
    type ProtocolError = QueryError;

    fn handle_error(&self, error: QueryError, context: &mut ConnectionContext) {
        let connection = context.connection_id();
        match error {
            QueryError::Cancelled => tracing::info!(?connection, "query cancelled"),
            QueryError::RowTooLarge { bytes } => {
                tracing::error!(?connection, bytes, "row exceeded the frame budget");
            }
        }
    }
}

fn rows() -> ResponseHandler<Envelope, QueryError> {
    Arc::new(|_request: &Envelope, _| {
        Box::pin(async {
            let frames: FrameStream<Envelope, QueryError> =
                Box::pin(futures::stream::iter(vec![
                    Ok(Envelope::new(ROWS, None, b"first".to_vec())),
                    Err(WireframeError::Protocol(QueryError::RowTooLarge { bytes: 70_000 })),
                ]));
            Response::Stream(frames)
        })
    })
}

fn main() -> wireframe::Result<()> {
    let app: WireframeApp = WireframeApp::new()?.route_fallible_response(ROWS, rows())?;
    let _app = app.with_protocol(Queries);
    Ok(())
}
```

The error must be `Debug + Send + Sync + 'static`. The application carries it
from the handler to the hook as an `ErasedProtocolError`, and the hook runs
when the value inside has the protocol's `ProtocolError` type. The compiler
does not check that it does. A value of any other type is logged as a warning
and skips `handle_error`; the reply still ends without a terminator and the
connection still closes. Cover each route that raises an error with a test that
raises it.

A protocol that should receive every error, whatever its type, declares
`type ProtocolError = ErasedProtocolError` and inspects the value with `is`,
`downcast_ref`, or `downcast`. A handler may likewise raise an
`ErasedProtocolError`; the hook then runs if the value it wraps has the
protocol's type.

Wireframe logs that a protocol error ended a reply, and the type names on a
mismatch, but never the error value. Log the value in `handle_error` if it is
safe to record.

`route_response` is the same registration with the error fixed to `()`. Keep
using it for replies that raise no typed error.

`protocol()` and `protocol_hooks()` name `ErasedProtocolError` as their error
type whatever the protocol declares, because they return the application's
adapter around it.

### When a peer vanishes mid-frame

A peer that disconnects between frames has simply finished. One that
disconnects inside a frame has lost something, and `on_eof` tells you what: an
`EofError::MidHeader` or `EofError::MidFrame`, along with the bytes that did
arrive. The built-in codecs support it. A custom decoder opts in by returning
`CodecError::Eof` from `decode_eof`, and should leave the incomplete bytes in
the buffer, so that the hook receives them:

<!-- tested-example: guide-decode-eof -->
```rust
use std::io;

use bytes::{Buf, BytesMut};
use tokio_util::codec::Decoder;
use wireframe::codec::{CodecError, EofError};

const HEADER: usize = 2;

struct ShortFrames;

impl Decoder for ShortFrames {
    type Item = Vec<u8>;
    type Error = io::Error;

    fn decode(&mut self, buffer: &mut BytesMut) -> Result<Option<Vec<u8>>, io::Error> {
        let Some(&[high, low]) = buffer.first_chunk::<HEADER>() else {
            return Ok(None);
        };
        // Two bytes cannot declare more than 64 KiB, which is this format's limit.
        let length = usize::from(u16::from_be_bytes([high, low]));
        if buffer.len() < HEADER + length {
            return Ok(None);
        }
        buffer.advance(HEADER);
        Ok(Some(buffer.split_to(length).to_vec()))
    }

    fn decode_eof(&mut self, buffer: &mut BytesMut) -> Result<Option<Vec<u8>>, io::Error> {
        if let Some(frame) = self.decode(buffer)? {
            return Ok(Some(frame));
        }
        let received = buffer.len();
        match buffer.first_chunk::<HEADER>() {
            // A clean close at a frame boundary.
            None if received == 0 => Ok(None),
            None => Err(CodecError::Eof(EofError::MidHeader {
                bytes_received: received,
                header_size: HEADER,
            })
            .into()),
            Some(header) => Err(CodecError::Eof(EofError::MidFrame {
                bytes_received: received - HEADER,
                expected: usize::from(u16::from_be_bytes(*header)),
            })
            .into()),
        }
    }
}

let mut whole = BytesMut::from(&[0, 2, 7, 7][..]);
assert_eq!(ShortFrames.decode_eof(&mut whole).expect("decodes"), Some(vec![7, 7]));

let mut cut_short = BytesMut::from(&[0, 5, 7][..]);
let error = ShortFrames.decode_eof(&mut cut_short).expect_err("truncated");
let reason = error.get_ref().and_then(|inner| inner.downcast_ref::<CodecError>());
assert!(matches!(reason, Some(CodecError::Eof(EofError::MidFrame { .. }))));
assert_eq!(cut_short.len(), 3, "the bytes are left for `on_eof`");
```

A frame the decoder rejects as malformed is a different matter. It reaches
[the recovery policy](#codec-recovery-policies), and neither `on_eof` nor
`handle_error`.

### Closing idle connections

A connection stays open for as long as its peer does, however quiet it is. To
bound that, give the application an inactivity deadline. Each connection then
expires its own deadline after the period passes without activity, and closes:

<!-- tested-example: guide-inactivity-deadline -->
```rust
use std::time::Duration;

use wireframe::{app::WireframeApp, inactivity::InactivityConfig};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let app: WireframeApp = WireframeApp::new()?;
    let _app = app.inactivity(InactivityConfig::new(Duration::from_secs(120)));
    Ok(())
}
```

`InactivityConfig::rearm_on` selects what counts as activity. Table 6 lists the
rules.

| `ActivityRule`     | What restarts the period                                                   |
| ------------------ | -------------------------------------------------------------------------- |
| `CompletedMessage` | A completed message, and the end of the reply to one. This is the default. |
| `InboundFrame`     | Every frame the codec decodes, as well as the above.                       |
| `Manual`           | Nothing; only application code does.                                       |

_Table 6: Activity rules for the inactivity deadline._

The bytes of a frame that has not finished arriving never restart the period,
and under the default rule neither does a fragment or a frame that only
continues a longer message. A peer cannot postpone the expiry by trickling a
message it never finishes. The expiry is still delivered only when the
connection is between units of work, as described at the end of this section,
so a handler or streamed reply that is still running holds it back. A reply
counts only as the end of a completed message's cycle: one that a streaming
handler sends before its request body has finished arriving does not restart
the period.

To record activity from application code, use the connection's
`InactivityHandle`, which `ConnectionContext::inactivity()` returns. `touch()`
restarts the period and `disarm()` silences the deadline until it is next
armed. The handle is cheap to clone and works from any task, so a protocol can
keep it from `on_connection_setup`, beside the connection's `PushHandle`. A
route handler cannot reach it yet.

When the deadline expires, the connection calls `on_inactivity_expired` on its
own task, with no frame part-written. The hook can queue frames for that
connection and chooses what happens next:

<!-- tested-example: guide-inactivity-protocol -->
```rust
use std::time::Duration;

use bytes::Bytes;
use wireframe::{
    app::{Envelope, WireframeApp},
    hooks::{ConnectionContext, WireframeProtocol},
    inactivity::{ActivityRule, InactivityConfig, InactivityDecision, InactivityExpiry},
    serializer::{BincodeSerializer, Serializer},
};

const GOODBYE: u32 = 99;

struct Goodbye;

impl WireframeProtocol for Goodbye {
    type Frame = Bytes;
    type ProtocolError = ();

    fn on_inactivity_expired(
        &self,
        expiry: &mut InactivityExpiry<Bytes>,
        _context: &mut ConnectionContext,
    ) -> InactivityDecision {
        let goodbye = Envelope::new(GOODBYE, None, b"idle for too long".to_vec());
        if let Ok(payload) = BincodeSerializer.serialize(&goodbye) {
            expiry.push_frame(Bytes::from(payload));
        }
        InactivityDecision::Close
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let period = Duration::from_secs(120);
    let mut expiry = InactivityExpiry::new(period);
    let decision = Goodbye.on_inactivity_expired(&mut expiry, &mut ConnectionContext::default());
    assert_eq!(decision, InactivityDecision::Close);
    assert_eq!(expiry.idle_for(), period);
    assert_eq!(expiry.into_frames().len(), 1);

    let config = InactivityConfig::new(period).rearm_on(ActivityRule::InboundFrame);
    let app: WireframeApp = WireframeApp::new()?;
    let _app = app.inactivity(config).with_protocol(Goodbye);
    Ok(())
}
```

A queued frame is written as a push is. It is a codec frame that passes through
`before_send`, and wireframe does not serialize it, so the hook serializes the
envelope the client expects. With the default codec the frame is the payload,
and the codec adds the length prefix. Table 7 lists the decisions.

| `InactivityDecision` | What the connection does                                                       |
| -------------------- | ------------------------------------------------------------------------------ |
| `Close`              | Writes queued pushes, then the hook's frames, and closes. This is the default. |
| `Rearm`              | Starts another full period, then writes the hook's frames.                     |
| `Disarm`             | Writes the hook's frames and stays open until activity arms the deadline.      |

_Table 7: Decisions an expiry hook can return._

The decision takes effect before the hook's frames are written. After `Rearm`
the new period therefore starts when the hook returns, and time spent writing
to a slow peer counts towards it.

A close for inactivity is a normal completion: no error is logged or counted,
and connection teardown runs once. A peer that has stopped reading cannot hold
it up: each closing frame has 30 seconds to be written, and a frame that takes
longer is abandoned along with those behind it. Without a protocol, an expired
connection simply closes.

A [close requested](#closing-a-connection) through the server-initiated close
API takes precedence over an expiry that is due at the same boundary. If the
connection has already been asked to close when it next reaches a boundary
between units of work, it carries out that close and flushes the output it had
already accepted; the expiry is not delivered. A close requested while a
handler or a streamed reply is running waits for that work, exactly as the
expiry does.

The deadline keeps running while a handler does, and an expiry is delivered
only between a connection's units of work. It therefore waits for a running
handler to return and for a streamed or multi-packet reply to finish, however
long that takes; bound a reply that may never end in the handler that produces
it. Under the default rule the end of the reply restarts the period, so a slow
handler does not cost the connection its deadline. A frame the connection read
before the deadline passed, but had not yet dispatched, is dispatched before
the expiry is delivered; it restarts the period only if the activity rule
counts it. A frame read after the deadline does not hold the expiry back.
`InactivityExpiry::idle_for()` reports the whole idle time. The deadline runs
on Tokio's clock, so a test can drive it with `tokio::time::pause`.

## Running servers

### Configuring and starting

`WireframeServer` starts unbound. `bind` or `bind_existing_listener` gives you
a server that can report its `local_addr` and run. Prefer `from_app` if you
already have an application. `WireframeServer::new` takes a factory instead,
which it calls **once per server run**, not once per connection. Either way,
the application is prepared before the server reports readiness, and failures
arrive as `ServerError` values:

<!-- tested-example: guide-server-configuration -->
```rust
use std::time::Duration;

use tokio::sync::oneshot;
use wireframe::{
    app::WireframeApp,
    server::{BackoffConfig, WireframeServer},
};

fn build_app() -> WireframeApp {
    WireframeApp::default().read_timeout_ms(250)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let backoff = BackoffConfig {
        initial_delay: Duration::from_millis(10),
        max_delay: Duration::from_secs(1),
    };
    let (ready_sender, ready) = oneshot::channel();
    let (stop, stopped) = oneshot::channel::<()>();

    let server = WireframeServer::new(build_app)
        .workers(4)
        .accept_backoff(backoff)
        .ready_signal(ready_sender)
        .bind("127.0.0.1:0".parse()?)?;
    assert_eq!(server.worker_count(), 4);

    let running = tokio::spawn(server.run_with_shutdown(async {
        drop(stopped.await);
    }));

    ready.await?;
    stop.send(()).expect("the server is waiting for shutdown");
    running.await??;
    Ok(())
}
```

Each worker runs an accept loop. The default count follows
`std::thread::available_parallelism`, which respects CPU quotas, and is never
below one. Any `accept` failure makes that worker back off exponentially and
retry, up to `max_delay`. A panic in a connection task is caught, logged, and
counted, and other connections carry on.

Per-connection state belongs in `on_connection_setup`, because the application
is shared among all connections.

### Shutting down

There are three ways to stop a server:

- `run` serves until Ctrl+C.
- `run_with_shutdown` serves until the future you give it completes. Dropping
  the returned future also cancels the accept loops and, in time, releases the
  listener, so keep it alive for as long as the server should run.
- `spawn` runs in the background and returns a cloneable `ServerShutdown`.
  `stop()` requests shutdown and is safe to call repeatedly, and
  `drained().await` returns `Ok(())` after the accept loops have exited and
  tracked connection tasks have returned. `ServerError::AbnormalTermination`
  signals an unexpected supervisor exit and gives no confirmation that the
  drain completed. Retain a clone to observe the result. Dropping the last
  clone also requests shutdown.

`stop_with_drain(deadline)` is a two-step stop for a server that has something
left to say. The accept loops stop at once, and every connection is then
[closed gracefully](#closing-a-connection) under the same deadline: it stops
reading, finishes the reply it is writing, writes the frames already queued on
its push lanes, and closes. Queue a farewell to each connection, then call it:

<!-- tested-example: guide-stop-with-drain -->
```rust,no_run
use std::time::Duration;

use bytes::Bytes;
use wireframe::{
    push::{PushPolicy, PushPriority},
    server::ServerShutdown,
    session::{ConnectionId, SessionRegistry},
};

/// Queue a farewell where there is room, stop, and report refused enqueues.
async fn announce_and_stop(
    registry: &SessionRegistry<Bytes>,
    shutdown: &ServerShutdown,
    farewell: Bytes,
) -> Result<Vec<ConnectionId>, Box<dyn std::error::Error>> {
    let mut refused = Vec::new();
    for (id, handle) in registry.active_handles() {
        // `try_push` does not await capacity, so a full lane or a peer that
        // stopped reading cannot delay the stop.
        let queued = handle.try_push(
            farewell.clone(),
            PushPriority::Low,
            PushPolicy::ReturnErrorIfFull,
        );
        if queued.is_err() {
            refused.push(id);
        }
    }
    shutdown.stop_with_drain(Duration::from_secs(10));
    shutdown.drained().await?;
    Ok(refused)
}
```

The loop covers the connections registered when `active_handles` ran. A
connection accepted between that call and `stop_with_drain` is drained without
a farewell, and so is one whose lane was full, whose frame was too large, or
whose rate limit had no permit; the example reports those refused enqueues.
`drained()` confirms that the server finished; it does not report whether each
queued frame reached its peer, and a successful enqueue does not guarantee its
write completed before the deadline. Use the awaited pushes only under an
external timeout, because the drain's deadline does not start until
`stop_with_drain` is called.

The deadline bounds the whole drain. A peer that stops reading, or a handler
that never returns, is abandoned when it passes, and the server then stops as
`stop()` would. A connection still waiting in `on_connection_setup` at the
deadline is dropped without teardown, because setup produced no state. A
teardown callback is never cut short, so `drained()` waits for a slow one:
bound teardown work explicitly. Calling `stop()` during the drain applies its
rules at once, so a write that would block is abandoned without waiting for the
deadline; a handler that never returns still keeps its connection until the
drain deadline. The first deadline wins, and `run` and `run_with_shutdown` have
no drain: use `spawn`.

The listener is released as soon as the last accept loop exits, independently
of in-flight connection tasks. A slow handler can delay `drained()` while the
address is already refusing new connections.

Shutdown closes idle connections and abandons an unfinished preamble. Active
work may be interrupted before a reply is written.

- **A pending request body or reply** can be abandoned on shutdown. A
  handler or other tracked task that has yet to return can still delay
  `drained()`. Bound slow handlers, or use `tokio::time::timeout` to bound the
  caller's wait.
- **A streamed reply** keeps going while its producer and its peer make
  progress. A producer that yields nothing for 30 seconds has its reply
  cancelled, and a write that would block is abandoned.
- **Queued pushes** may be discarded by `stop()`. `stop_with_drain` attempts
  to write them first, only until its deadline; if the peer stops reading and
  the deadline expires, they may be abandoned. See
  [closing and shutdown](#pushes-closing-and-shutdown).

For a test that needs a real server with the application's protocol
configuration, pass a configured, unbound `WireframeServer` to
`wireframe_testing::spawn_wireframe_server`. The returned
`RunningWireframeServer` provides the bound address through `local_addr()`. The
helper installs its own `ready_signal`, so leave that setting unset. Dropping
the handle requests shutdown synchronously. Await `shutdown()` to observe the
drain within its configured timeout. See the
[server lifecycle harness](wireframe-testing-crate.md#protocol-agnostic-server-lifecycle-harness)
for listener and timeout options.

### Limits at a glance

Table 8 summarizes the server's defaults.

| Setting                  | Default                 | What it does                                                                                      |
| ------------------------ | ----------------------- | ------------------------------------------------------------------------------------------------- |
| `buffer_capacity`        | 1024 bytes              | The largest frame; a larger one is a decoder error, which closes the connection.                  |
| `read_timeout_ms`        | 100 ms                  | A housekeeping interval: on expiry, stale fragmentation state is purged.                          |
| `inactivity`             | Off                     | Closes a connection that completes no message; see [idle connections](#closing-idle-connections). |
| Deserialization failures | 10                      | Closes the connection; a fully dispatched message resets the count.                               |
| `preamble_timeout`       | 10 seconds              | Bounds a preamble read; on expiry, the failure handler runs and the connection closes.            |
| Decode limit             | 16 MiB                  | Bounds peer-declared container lengths in bundled decoders; fixed.                                |
| Memory budgets           | 16, 64, 64 × frame size | See [memory budgets](#per-connection-memory-budgets).                                             |
| Assembly size cap        | 16 × min(frame, 16 MiB) | The largest assembled message; see [assembly limits](#assembly-size-cap-and-expiry).              |
| Assembly expiry          | 30 seconds              | Evicts a partial message this long after its first frame; cannot be disabled.                     |
| Concurrent assemblies    | 64                      | See [concurrent assembly cap](#concurrent-assembly-cap).                                          |
| Fragmentation            | Off                     | See [fragmentation](#fragmentation).                                                              |

_Table 8: Server limits and their defaults._

**`read_timeout_ms` does not close idle connections**, despite its name. A
quiet peer stays connected until it disconnects, the application
[closes the connection](#closing-a-connection), or the process exits. To bound
idle time, configure an [inactivity deadline](#closing-idle-connections), or
bound it at the protocol level, such as with a heartbeat whose timer closes a
silent connection.

There is no built-in Transport Layer Security (TLS), so terminate it upstream.

## Observability

### Logs

Wireframe emits through both `tracing` and `log`. Connection diagnostics, such
as unrouted messages and rejected frames, go through `log`, while `tracing`
events are also forwarded to any installed `log` logger. Wireframe does not
install anything itself, so without a logger or subscriber these messages are
lost. Install one early in start-up:

<!-- tested-example: guide-tracing-subscriber -->
```rust
fn main() {
    tracing_subscriber::fmt().init();
    // Start the application here.
}
```

This needs `tracing-subscriber` in your own dependencies. Its default features
include the bridge that receives `log` records.

### Metrics

With the default `metrics` feature, Wireframe records through the
[`metrics`](https://crates.io/crates/metrics) facade, so any recorder your
application installs receives them. With the feature off, the helpers do
nothing, so instrumentation can stay in place. Prometheus takes two steps,
because the exporter is your dependency:

<!-- tested-example: guide-prometheus-dependency -->
```toml
[dependencies]
metrics-exporter-prometheus = "0.18"
```

<!-- tested-example: guide-prometheus-recorder -->
```rust
use std::time::Duration;

use metrics_exporter_prometheus::PrometheusBuilder;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let prometheus = PrometheusBuilder::new().install_recorder()?;

    // `install_recorder` does not start the exporter's upkeep task, and without
    // it histogram storage grows until a scrape renders it.
    let upkeep_handle = prometheus.clone();
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_secs(5));
            upkeep_handle.run_upkeep();
        }
    });

    // Start the application after installing the recorder, and serve this text
    // however suits your application.
    let _scrape_output = prometheus.render();
    Ok(())
}
```

`PrometheusBuilder::build` and `install` start the upkeep task for you, so use
those if you would rather let the exporter own it. Table 9 lists the server
metrics. Label values are from fixed sets, so application data never becomes a
label.

| Metric                                                    | Kind      | Records                                                     |
| --------------------------------------------------------- | --------- | ----------------------------------------------------------- |
| `wireframe_frames_processed_total`                        | Counter   | Frames, by direction.                                       |
| `wireframe_errors_total`                                  | Counter   | Errors, by kind.                                            |
| `wireframe_connection_panics_total`                       | Counter   | Panicking connection tasks.                                 |
| `wireframe_decode_rejections_total`                       | Counter   | Decode limit rejections, by path and reason.                |
| `wireframe_preamble_rejections_total`                     | Counter   | Rejected preambles.                                         |
| `wireframe_message_assemblies_expired_total`              | Counter   | Partial messages evicted at their expiry, by `kind`.        |
| `wireframe_app_response_sends_total`                      | Counter   | Response send attempts, by `outcome`.                       |
| `wireframe_application_preparations_total`                | Counter   | Preparation attempts, by `outcome`.                         |
| `wireframe_application_preparation_duration_seconds`      | Histogram | Preparation time, by `outcome`.                             |
| `wireframe_prepared_connection_uses_total`                | Counter   | Connections handled by a `PreparedApp`.                     |
| `wireframe_server_startup_failures_total`                 | Counter   | Failed server starts.                                       |
| `wireframe_server_startup_duration_seconds`               | Histogram | Server start time.                                          |
| `wireframe_server_accept_loops_exited_total`              | Counter   | Accept loops that have exited.                              |
| `wireframe_server_supervisor_cancellations_total`         | Counter   | Supervisor cancellations.                                   |
| `wireframe_server_supervisor_abnormal_terminations_total` | Counter   | Unexpected supervisor exits.                                |
| `wireframe_connections_active`                            | Gauge     | Accepted connections, and actors you run yourself.          |
| `wireframe_codec_errors_total`                            | Counter   | Decoder failures, by `error_type` and `recovery_policy`.    |
| `wireframe_response_cancellations_total`                  | Counter   | Streamed replies cut short, by `reason`.                    |
| `wireframe_push_writes_abandoned_total`                   | Counter   | Pushed frames dropped before delivery, by `reason`.         |
| `wireframe_push_rate_limited_total`                       | Counter   | Only `try_push` calls refused by the rate limit.            |
| `wireframe_push_refusals_total`                           | Counter   | Awaited pushes refused while setup holds a full lane.       |
| `wireframe_push_drops_total`                              | Counter   | Pushes lost to a drop policy, by `policy` and `outcome`.    |
| `wireframe_inactivity_expiries_total`                     | Counter   | Expired inactivity deadlines, by `decision`.                |
| `wireframe_native_session_terminations_total`             | Counter   | Native sessions ended by a session error, by `error_class`. |
| `wireframe_native_close_grace_expiries_total`             | Counter   | Native close-grace expiries.                                |

_Table 9: Server metrics._

A connection counts in `wireframe_connections_active` from `accept` until its
task ends, so the gauge covers the preamble and teardown, and is released after
a panic.

The `kind` label of `wireframe_message_assemblies_expired_total` is `buffered`
for a partial message held for a buffered route and `streaming` for one being
delivered to a streaming handler. A rising count points to peers that start
messages and stall, or to an expiry shorter than your slowest honest sender.

The `recovery_policy` label of `wireframe_codec_errors_total` is the policy
that was applied, rather than the one a hook asked for. The cancellation
`reason` labels are `idle_grace_expired` and `shutdown`; the abandonment
`reason` labels add `close_deadline` and `close_immediate`. The `outcome` of
`wireframe_push_drops_total` is `no_dlq`, `dlq_full`, or `dlq_closed`, and a
frame that the dead-letter queue accepted is not counted. The `decision` of
`wireframe_inactivity_expiries_total` is `close`, `rearm`, or `disarm`. The
`error_class` of `wireframe_native_session_terminations_total` is `malformed`,
`adapter`, `contract`, `resource_exhausted`, or `transport`, and the same label
appears as the `error_class` field on the native session termination warning.
The warning never includes error text, because a decoder, adapter or transport
error can carry peer-derived bytes; the connection result still returns the
original error. A native connection refused before the adapter opens because
the ledger generation space is exhausted counts as `resource_exhausted`.
`wireframe_native_close_grace_expiries_total` has no labels and counts native
write-half shutdowns that exceeded their close grace. A flush or shutdown
failure during a graceful close logs a warning with `stage="native_shutdown"`,
the `operation` (`flush` or `shutdown`) and the bounded `error_kind` of the I/O
error; the grace expiry logs a warning with the same stage and `grace_ms`.

With metrics enabled, compare `wireframe_native_sessions_accepted_total`
(successful opens) with `wireframe_native_operations_dispatched_total` (handler
starts). The `wireframe_native_handler_duration_seconds` histogram measures
calls that returned and excludes adapter completion and transport I/O. The
`wireframe_native_operations_settled_total` counter records ledger removals by
`outcome` (`completed`, `closed`, `cancelled` or `processing_panicked`). Queued
operations can settle before their handlers start.

For resource and contract failures, inspect
`wireframe_native_session_error_details_total` by `error_class` and `detail`.
For example, `pending_operations` identifies exhausted pending capacity. The
termination warning names the `resource_kind` or `contract_error`. Enable debug
tracing for the `native.session` and `native.dispatch` spans.

The `outcome` of `wireframe_app_response_sends_total` is one of `success`,
`serialization_failure`, `codec_rejected`, or `transport_failure`. A failed
send also logs a warning with a matching `category`, along with a `stage` of
`serialize` or `write`, so that logs and metrics can be correlated. The
`reason` of `wireframe_push_refusals_total` is `setup`, the window in which a
connection's setup callback has not returned and nothing drains its lanes.

#### Streaming body metrics

The `metrics` feature exposes a process-wide
`wireframe_streaming_body_outcomes_total` counter. Its `outcome` label names
delivery (`delivered`), failure reported to the handler (`terminal`), a body or
chunk discarded before completion (`abandoned`), a bounded wait for chunk
admission or failure delivery (`admission_timeout` or `delivery_timeout`), or a
dispatch with no live or registered handler (`no_handler`).

- `wireframe_streaming_body_bytes_queued` measures bytes queued for handlers,
  including bytes reserved by a chunk waiting for channel space. Read it
  alongside `admission_timeout` to detect pressure. Fragment and assembly
  buffers and parked messages can also hold admission back.
- `wireframe_streaming_bodies_parked` counts complete messages waiting behind
  a live body. It can rise when peers pipeline requests, and drops when the
  queue drains or the connection ends.

Neither gauge identifies a connection. The structured events expose `operation`,
`error_category`, and the message ID or assembly key to help correlate
failures. Some delivery events also carry a correlation ID, which a peer can
omit or reuse. A `prefilled_body` warning with `admission_timeout` means a
completed body could not enter the queue in time. A declared-total breach is
rejected during assembly. Payload bytes are excluded from the logs.

## The client runtime

`WireframeClient` uses the same framing and serialization contracts as the
server, so both ends of a protocol share one definition. Its default framing is
a length prefix that matches the server's default codec; a protocol with its own
`FrameCodec` installs that codec on the client as well, as
[Framing with the server's codec](#framing-with-the-servers-codec) describes.

### Connecting and calling

Align the frame limit with the server's `buffer_capacity`, because the two are
configured separately and a mismatch fails only once a message crosses the
smaller one:

<!-- tested-example: guide-client-connect -->
```rust,no_run
use std::time::Duration;

use wireframe::{
    app::Envelope,
    client::{ClientCodecConfig, SocketOptions, WireframeClient},
    correlation::CorrelatableFrame,
    message::Message,
};

#[derive(bincode::Encode, bincode::BorrowDecode)]
struct Login {
    username: String,
}

#[derive(bincode::Encode, bincode::BorrowDecode)]
struct LoginAck {
    username: String,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let socket = SocketOptions::default()
        .nodelay(true)
        .keepalive(Some(Duration::from_secs(30)));

    let mut client = WireframeClient::builder()
        .codec_config(ClientCodecConfig::default().max_frame_length(2048))
        .socket_options(socket)
        .connect("127.0.0.1:7878".parse()?)
        .await?;

    let login = Login {
        username: "guest".to_string(),
    };
    let request = Envelope::new(1, None, login.to_bytes()?);
    let response: Envelope = client.call_correlated(request).await?;
    let (ack, _) = LoginAck::from_bytes(response.payload_bytes())?;
    assert_eq!(ack.username, "guest");
    assert!(response.correlation_id().is_some());

    // Dropping the client without `close` skips the teardown hook.
    client.close().await;
    Ok(())
}
```

To try it against a real server, run the echo example and its login client from
a clone of the repository, in two terminals:

<!-- tested-example: guide-run-client-example -->
```bash
cargo run --example echo --features examples
cargo run --example client_echo_login --features examples
```

Table 10 lists what you can configure on the builder.

| Surface            | API                                            | Default                                               | Use when                                              |
| ------------------ | ---------------------------------------------- | ----------------------------------------------------- | ----------------------------------------------------- |
| Serializer         | `serializer(...)`                              | `BincodeSerializer`                                   | The protocol uses another encoding.                   |
| Frame limits       | `codec_config(ClientCodecConfig)`              | 4-byte big-endian prefix, 1024-byte frames            | The server's limit differs from the default.          |
| Frame codec        | `with_codec(F)`                                | `ClientCodecConfig`, the length prefix above          | The server frames with its own `FrameCodec`.          |
| Socket tuning      | `socket_options(SocketOptions)`                | Operating system defaults                             | You need `TCP_NODELAY` or a keepalive policy.         |
| Preamble           | `with_preamble(T)`                             | Disabled                                              | The protocol negotiates before framed traffic.        |
| Preamble timeout   | `preamble_timeout(Duration)`                   | 10 seconds; disable with `disable_preamble_timeout()` | A stalled handshake should fail fast or wait unbound. |
| Setup hook         | `on_connection_setup(...)`                     | Disabled                                              | You keep per-connection state.                        |
| Teardown hook      | `on_connection_teardown(...)`                  | Disabled                                              | Closing should flush or release something.            |
| Error hook         | `on_error(...)`                                | Disabled                                              | Failures should reach your observability.             |
| Before-send hook   | `before_send(...)`, `try_before_send(...)`     | Disabled                                              | You inspect or change bytes, or reject a frame.       |
| After-receive hook | `after_receive(...)`, `try_after_receive(...)` | Disabled                                              | You inspect, change, or verify a frame.               |
| Tracing            | `tracing_config(TracingConfig)`                | INFO connect and close, DEBUG data; timing off        | You want other span levels, or per-command timing.    |
| Pool               | `connect_pool(addr, ClientPoolConfig)`         | Disabled; needs the `pool` feature                    | You want reusable sockets and bounded fan-out.        |

_Table 10: Client builder configuration._

The preamble deadline is independent of builder call order, survives
`with_preamble`, and yields to the last of `preamble_timeout` and
`disable_preamble_timeout`.

### Framing with the server's codec

A server that calls `WireframeApp::with_codec` no longer speaks the default
length prefix, so its client needs the same codec. Pass it to `with_codec` on
the client builder. The client then builds its transport from that codec's
decoder and encoder, wraps each serialized message with `wrap_payload`, and
takes its limits from the codec: `max_frame_length` sizes the read buffer, and
`max_payload_length` bounds each `send_streaming` chunk:

<!-- tested-example: guide-client-frame-codec -->
```rust,no_run
use wireframe::{
    app::Envelope,
    client::WireframeClient,
    codec::{FrameCodec, examples::MysqlFrameCodec},
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Build the codec once and hand a clone to each end, so the server's
    // `with_codec` and the client's cannot drift apart.
    let codec = MysqlFrameCodec::new(4096);

    let mut client = WireframeClient::builder()
        .with_codec(codec.clone())
        .connect("127.0.0.1:7878".parse()?)
        .await?;
    assert_eq!(client.codec().max_frame_length(), 4096);

    let request = Envelope::new(1, None, b"ping".to_vec());
    let _reply: Envelope = client.call_correlated(request).await?;

    client.close().await;
    Ok(())
}
```

`with_codec` keeps every other builder setting. The length-prefix settings
`codec_config`, `max_frame_length`, and `length_format` describe
`ClientCodecConfig` only, so they are unavailable once `with_codec` installs a
codec of another type; configure that codec before you pass it in. Passing a
`ClientCodecConfig` to `with_codec` keeps the builder on the default codec
type, and the settings stay available. `WireframeClient::codec` returns the
installed codec, and `WireframeClient::codec_config` remains for a client on
the default.

Three limits apply to a client with a replacement codec:

- The client still reads the correlation identifier from the deserialized
  message. It does not consult `FrameCodec::correlation_id`, so a protocol that
  carries its identifier only in the frame header cannot use `call_correlated`
  yet.
- Fragmentation and message assembly are opt-in on the client builder, and both
  operate on envelope-shaped messages. With any codec, the wire payload must
  decode as a Wireframe `Envelope` for either layer to apply.
- `connect_pool` is available on the default codec only.

A type annotation that must accept any codec names it as the fourth parameter:
`WireframeClient<S, T, C, F>`. Omitting it means the default, so existing
annotations keep their meaning.

For screen readers: the following sequence diagram shows the client lifecycle:
connect, optional preamble exchange, message exchange, error handling, and
teardown.

<!-- tested-example: guide-client-lifecycle -->
```mermaid
sequenceDiagram
    participant App as Application
    participant Builder as WireframeClientBuilder
    participant Stream as TcpStream
    participant Hooks as Client hooks
    App->>Builder: connect(addr)
    Builder->>Stream: apply socket options + connect
    alt preamble configured
        Builder->>Stream: write/read preamble
        Builder->>Builder: preamble reply/failure callbacks
    end
    Builder->>Hooks: on_connection_setup
    App->>Stream: send / receive / call / call_correlated
    App->>Hooks: on_error (if operation fails)
    App->>Builder: close()
    Builder->>Hooks: on_connection_teardown
```

_Figure 2: The client connection lifecycle._

### Correlated messages

The client works at two levels. `send`, `receive`, and `call` handle message
types directly. The envelope-aware methods work with any `Packet`, and generate
correlation identifiers from a per-client counter, which `next_correlation_id`
also exposes:

- `send_envelope` sends, generating an identifier if none is set, and returns
  it.
- `receive_envelope` reads the next frame as a packet.
- `call_correlated` does both, and returns `ClientError::CorrelationMismatch`
  if the identifiers differ.

Use `send_envelope` and `receive_envelope` separately when you want more
control:

<!-- tested-example: guide-client-correlation -->
```rust,no_run
use wireframe::{
    app::Envelope,
    client::{ClientError, WireframeClient},
    correlation::CorrelatableFrame,
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut client = WireframeClient::builder()
        .connect("127.0.0.1:7878".parse()?)
        .await?;

    let correlation_id = client.send_envelope(Envelope::new(1, None, b"payload".to_vec())).await?;
    let response: Envelope = client.receive_envelope().await?;
    assert_eq!(response.correlation_id(), Some(correlation_id));

    let outcome: Result<Envelope, ClientError> = client.call_correlated(Envelope::new(1, None, vec![])).await;
    match outcome {
        Ok(response) => println!("{} bytes", response.payload_bytes().len()),
        Err(ClientError::CorrelationMismatch { expected, received }) => {
            eprintln!("expected {expected:?}, received {received:?}");
        }
        Err(other) => eprintln!("request failed: {other}"),
    }
    Ok(())
}
```

### Native correlation and multiplexed sessions

The envelope helpers above need the correlation key inside the serialized
message, and they borrow the client mutably, so one connection carries one
outstanding exchange. Protocols that put the key in the frame header, and that
interleave several requests on one connection, use `client::multiplex` instead.
It is additive; `WireframeClient` and the pool keep their existing behaviour.

A `FrameCorrelation` adapter says where the key lives. It names the codec's
frame type and an associated key type, stamps an outbound key into the frame's
native metadata, and returns the key of an inbound reply. Keys stay native:
nothing is cast or hashed into `u64`, and payload bytes are never rewritten.

`multiplex` returns a cloneable `MultiplexHandle` and a `MultiplexDriver`. Run
the driver, normally in its own task; it owns the transport, routes each reply
to the waiter registered under its key, and settles every waiter when the
session ends. The driver frames through the supplied `FrameCodec` only, so
exchange any preamble before handing over the stream. One adapter instance is
shared by the handle and the driver, so an adapter may keep state.

The caller supplies and owns the keys. A published key stays reserved until its
reply arrives or the session closes, and dropping a waiter before publication
releases the key at once. Reusing a reserved key fails with
`ClientError::DuplicateCorrelationKey`, and a full session fails with
`ClientError::PendingLimitReached { limit }`. The limit includes requests whose
caller has gone away but whose reply may still arrive, so it bounds memory as
well as concurrency. `pending_count` reports that occupancy, and
`unmatched_frames` counts inbound frames that matched no waiter.

`close` fences new calls, prevents a queued request or ready reply from passing
the fence, settles the outstanding ones and stops the driver. When every handle
is gone, the driver keeps reading until the last retained key retires, then
stops. When the peer closes, the driver fails, or the host drops the driver
future, every retained waiter receives
`ClientError::SessionClosed { published }`. The flag says whether the request
may have reached the peer, so an unpublished request can be retried without
duplicate risk, while a published one must be treated as possibly executed.
Dropping one call future does not affect the others.

<!-- tested-example: guide-client-multiplex -->
```rust,no_run
use std::io;

use bytes::{Buf, BufMut, Bytes, BytesMut};
use tokio_util::codec::{Decoder, Encoder};
use wireframe::{
    client::{ClientError, FrameCorrelation, MultiplexConfig, multiplex},
    codec::FrameCodec,
};

#[derive(Clone, Debug)]
struct KeyedFrame {
    key: u32,
    payload: Bytes,
}

/// Largest payload either direction accepts.
const MAX_FRAME_LENGTH: usize = 1024;

/// Frames carry an 8-byte header: the correlation key and the payload length.
#[derive(Clone, Debug)]
struct KeyedCodec;

struct KeyedDecoder;

impl Decoder for KeyedDecoder {
    type Item = KeyedFrame;
    type Error = io::Error;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<KeyedFrame>, io::Error> {
        if src.len() < 8 {
            return Ok(None);
        }
        let mut header = &src[..8];
        let key = header.get_u32();
        let payload_len = header.get_u32() as usize;
        if payload_len > MAX_FRAME_LENGTH {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too large"));
        }
        if src.len() < 8 + payload_len {
            return Ok(None);
        }
        src.advance(8);
        let payload = src.split_to(payload_len).freeze();
        Ok(Some(KeyedFrame { key, payload }))
    }
}

struct KeyedEncoder;

impl Encoder<KeyedFrame> for KeyedEncoder {
    type Error = io::Error;

    fn encode(&mut self, frame: KeyedFrame, dst: &mut BytesMut) -> Result<(), io::Error> {
        if frame.payload.len() > MAX_FRAME_LENGTH {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "frame too large"));
        }
        let payload_len = u32::try_from(frame.payload.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "frame too large"))?;
        dst.put_u32(frame.key);
        dst.put_u32(payload_len);
        dst.put_slice(&frame.payload);
        Ok(())
    }
}

impl FrameCodec for KeyedCodec {
    type Frame = KeyedFrame;
    type Decoder = KeyedDecoder;
    type Encoder = KeyedEncoder;

    fn decoder(&self) -> KeyedDecoder { KeyedDecoder }

    fn encoder(&self) -> KeyedEncoder { KeyedEncoder }

    fn frame_payload(frame: &KeyedFrame) -> &[u8] { &frame.payload }

    fn wrap_payload(&self, payload: Bytes) -> KeyedFrame { KeyedFrame { key: 0, payload } }

    fn max_frame_length(&self) -> usize { MAX_FRAME_LENGTH }
}

/// The key lives in the header, so stamping never touches the payload.
#[derive(Clone)]
struct HeaderKey;

impl FrameCorrelation for HeaderKey {
    type Frame = KeyedFrame;
    type Key = u32;

    fn stamp_key(&self, frame: &mut KeyedFrame, key: &u32) { frame.key = *key; }

    fn reply_key(&self, frame: &KeyedFrame) -> Option<u32> { Some(frame.key) }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let stream = tokio::net::TcpStream::connect("127.0.0.1:7878").await?;
    let (handle, driver) = multiplex(
        stream,
        KeyedCodec,
        HeaderKey,
        MultiplexConfig::default().max_pending(16),
    );
    let driver_task = tokio::spawn(driver.run());

    // The caller chooses the keys; 10 and 11 are outstanding together.
    let first = handle.clone();
    let second = handle.clone();
    let (a, b) = tokio::join!(
        first.call_payload(10, Bytes::from_static(b"ping")),
        second.call_payload(11, Bytes::from_static(b"pong")),
    );
    println!("outstanding: {}", handle.pending_count());

    for outcome in [a, b] {
        match outcome {
            Ok(reply) => println!("{} bytes for key {}", reply.payload.len(), reply.key),
            Err(ClientError::PendingLimitReached { limit }) => eprintln!("limit {limit}"),
            Err(ClientError::DuplicateCorrelationKey) => eprintln!("key already in use"),
            Err(ClientError::SessionClosed { published }) => {
                eprintln!("session closed (published: {published})");
            }
            Err(other) => eprintln!("request failed: {other}"),
        }
    }

    handle.close();
    driver_task.await??;
    Ok(())
}
```

The session does not allocate keys, decide when a key may be reused, or
classify unsolicited frames; those are protocol decisions. Delivering
unsolicited inbound frames is tracked separately by issue #1028.

With the `metrics` feature enabled, the session emits
`wireframe_multiplex_pending_requests` (a gauge of retained entries across
every multiplexed session in the process),
`wireframe_multiplex_unmatched_frames_total`, and three labelled counters:
`wireframe_multiplex_settlements_total` by `published`,
`wireframe_multiplex_rejections_total` by `reason` (`closed`, `duplicate`, or
`limit`), and `wireframe_multiplex_session_terminations_total` by `reason`
(`peer_eof`, `closed`, `handles_dropped`, `read_error`, `write_error`, or
`driver_dropped`). Use `pending_count` and `pending_limit` for one session's
occupancy.

Each call runs under a debug-level `multiplex_call` span carrying the
correlation key and the `ok` or `err` result, and the driver runs under a
`multiplex_session` span that records the same. Read and write failures are
logged at `warn`. Multiplex sessions do not take a `TracingConfig`; the
sequential client's configuration remains the only level control.

### Client preamble exchange

`with_preamble` sends a preamble immediately after connecting. To read the
server's answer, use `on_preamble_reply`; it must return any bytes it read
beyond that answer so that they can be replayed to the framing layer. A reply
handler reports a protocol-defined refusal with
`PreambleExchangeError::rejected`, which becomes
`ClientError::PreambleRejected`:

<!-- tested-example: guide-client-preamble -->
```rust,no_run
use std::io;

use futures::FutureExt;
use wireframe::{
    client::{PreambleExchangeError, WireframeClient},
    preamble::read_preamble,
};

#[derive(bincode::Encode, bincode::BorrowDecode)]
struct ClientHello {
    version: u16,
}

#[derive(bincode::BorrowDecode)]
struct ServerAck {
    accepted: bool,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = WireframeClient::builder()
        .with_preamble(ClientHello { version: 1 })
        .on_preamble_reply(|_preamble, stream| {
            async move {
                let (ack, leftover) = read_preamble::<_, ServerAck>(stream)
                    .await
                    .map_err(|error| PreambleExchangeError::Io(io::Error::other(error)))?;
                if !ack.accepted {
                    return Err(PreambleExchangeError::rejected("server refused version 1"));
                }
                Ok(leftover)
            }
            .boxed()
        })
        .on_preamble_failure(|error, _stream| {
            async move {
                eprintln!("preamble exchange failed: {error}");
                Ok(())
            }
            .boxed()
        })
        .connect("127.0.0.1:7878".parse()?)
        .await?;
    client.close().await;
    Ok(())
}
```

The exchange is bounded by `DEFAULT_PREAMBLE_TIMEOUT`, which is 10 seconds, the
same default the server uses. Three properties matter:

- **The deadline is order-independent.** `preamble_timeout` stores the value
  on the builder, so it applies whether it is called before or after
  `with_preamble`. The last call to `preamble_timeout` or
  `disable_preamble_timeout` wins. Values below 1 ms clamp to 1 ms.
- **The deadline covers the exchange only.** It starts before the preamble is
  written and ends after the reply handler returns. TCP connect and the
  `on_preamble_failure` callback run outside it. Wrap `connect` in an outer
  `tokio::time::timeout` to bound the whole operation; cancelling that future
  also cancels the exchange, but it does not guarantee that the failure handler
  runs.
- **Selecting a preamble resets the handlers.** A later `with_preamble` keeps
  the deadline but clears any reply and failure handlers registered for the
  previous preamble type.

`on_preamble_success` remains for handlers that report failure as
`std::io::Error`; its errors surface as `ClientError::PreambleRead`. It and
`on_preamble_reply` share one slot, so the last one called wins. Prefer
`on_preamble_reply` when the protocol's refusal is itself data the caller wants
to match without downcasting an I/O error.

Failures surface as:

- `ClientError::PreambleTimeout` when the deadline passes.
- `ClientError::PreambleRead` when the reply handler cannot read or decode the
  answer, including when a legacy handler returns an `io::Error`.
- `ClientError::PreambleRejected` when the reply handler reports a
  protocol-defined refusal. The original error remains reachable through
  `Error::source`.
- `ClientError::PreambleEncode` when the preamble cannot be encoded.
- `ClientError::PreambleWrite` when the socket write or flush fails.

#### Text and server-first greetings

A protocol whose first message is text, or whose server speaks first, does not
fit a bincode preamble. Use the unit preamble, which encodes to no bytes, and
perform the greeting I/O in a reply handler. The handler must buffer to the
protocol's delimiter, enforce a size limit, and return everything after the
greeting as leftover bytes:

<!-- tested-example: guide-client-preamble-greeting -->
```rust,no_run
use std::io;

use futures::FutureExt;
use tokio::io::AsyncReadExt;
use wireframe::client::{PreambleExchangeError, WireframeClient};

const MAX_GREETING: usize = 64;

async fn read_greeting(
    stream: &mut tokio::net::TcpStream,
) -> Result<(Vec<u8>, Vec<u8>), PreambleExchangeError> {
    let mut buffer = Vec::new();
    loop {
        let mut chunk = [0_u8; 16];
        let read = stream
            .read(&mut chunk)
            .await
            .map_err(PreambleExchangeError::Io)?;
        if read == 0 {
            return Err(PreambleExchangeError::Io(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "greeting ended before its delimiter",
            )));
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(end) = buffer.iter().position(|byte| *byte == b'\n') {
            // The delimiter can arrive in the same read that crosses the
            // limit, so check its position before accepting the line. Bytes
            // after the delimiter belong to the framing layer.
            if end > MAX_GREETING {
                return Err(PreambleExchangeError::Io(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "greeting too long",
                )));
            }
            let leftover = buffer.split_off(end + 1);
            return Ok((buffer, leftover));
        }
        if buffer.len() > MAX_GREETING {
            return Err(PreambleExchangeError::Io(io::Error::new(
                io::ErrorKind::InvalidData,
                "greeting too long",
            )));
        }
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = WireframeClient::builder()
        .with_preamble(())
        .on_preamble_reply(|_preamble, stream| {
            async move {
                let (greeting, leftover) = read_greeting(stream).await?;
                if !greeting.starts_with(b"+OK") {
                    return Err(PreambleExchangeError::rejected(format!(
                        "server refused the session: {}",
                        String::from_utf8_lossy(&greeting)
                    )));
                }
                Ok(leftover)
            }
            .boxed()
        })
        .connect("127.0.0.1:7878".parse()?)
        .await?;
    client.close().await;
    Ok(())
}
```

This unit-preamble pattern is the supported route until the negotiated
transport entry point in
[RFC 0005](rfcs/rfc-0005-negotiated-transport-entry-points.md) lands. The
[client design](wireframe-client-design.md) records the rationale.

### Running the client over a supplied transport

`connect` dials a TCP address. To use an already open stream instead — a
TLS-wrapped socket, a Unix socket, a tunnel, a stdio pipe, or an in-memory
duplex pair — call `for_stream` to select its type and `connect_with` to hand
it over. The client takes exclusive protocol ownership of the stream and runs
the preamble exchange over it. Builder socket options are ignored, because
there is no socket to configure.

The builder's stream type defaults to `TcpStream`. Call `for_stream::<W>()`
before registering a preamble callback, because a callback is typed for the
stream it reads from. `connect_with` then accepts exactly that stream type.

`into_transport` ends framed ownership without closing the connection. It
flushes accepted frames, runs the teardown hook exactly as `close` does, and
returns the stream with every byte the framing layer read but did not consume.
The bytes are in wire order: framing-buffer bytes come first, followed by any
preamble leftover not yet read. Consume them before reading the returned
stream; together they continue at the exact position the framed client stopped.
A custom codec whose decoder consumes part of an incomplete frame into its own
state cannot return those bytes; the default client codec leaves every
incomplete frame in the buffer.

<!-- tested-example: guide-client-supplied-transport -->
```rust,no_run
use futures::FutureExt;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt, DuplexStream};
use wireframe::client::WireframeClient;

#[derive(bincode::Encode, bincode::BorrowDecode)]
struct Hello {
    version: u16,
}

/// Read exactly `buf`: handed-over bytes first, then the stream.
async fn read_exact_raw<S>(
    stream: &mut S,
    unread: &mut Vec<u8>,
    buf: &mut [u8],
) -> std::io::Result<()>
where
    S: AsyncRead + Unpin,
{
    let from_unread = unread.len().min(buf.len());
    let (prefix, rest) = buf.split_at_mut(from_unread);
    prefix.copy_from_slice(&unread[..from_unread]);
    unread.drain(..from_unread);
    stream.read_exact(rest).await.map(|_| ())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The peer acknowledges the one-byte callback read and sends the first
    // raw header, so the preamble exchange can finish.
    let (stream, mut peer) = tokio::io::duplex(1024);
    let peer_task = tokio::spawn(async move {
        let mut preamble = [0_u8; 2];
        peer.read_exact(&mut preamble).await?;
        peer.write_all(&[0x01]).await?;
        peer.write_all(&[0xAB; 16]).await?;
        Ok::<(), std::io::Error>(())
    });

    let client = WireframeClient::builder()
        .for_stream::<DuplexStream>()
        .with_preamble(Hello { version: 1 })
        .on_preamble_success(|_hello, stream| {
            async move {
                let mut accepted = [0_u8; 1];
                stream.read_exact(&mut accepted).await?;
                if accepted[0] != 0x01 {
                    return Err(std::io::Error::other("peer rejected the handshake"));
                }
                Ok(Vec::new())
            }
            .boxed()
        })
        .connect_with(stream)
        .await?;

    let (mut raw, unread) = client.into_transport().await?;
    let mut unread = unread;
    let mut header = [0_u8; 16];
    read_exact_raw(&mut raw, &mut unread, &mut header).await?;
    // `unread` now starts at the first body byte, ready for the next read.
    let _body_prefix = unread;
    peer_task.await??;
    Ok(())
}
```

### Lifecycle and request hooks

Lifecycle hooks mirror the server's. Setup runs after connecting and any
preamble, and its state goes to teardown when you call `close()`. Dropping a
client without calling `close()` skips teardown. Register setup first, because
it resets the teardown hook.

The error hook sees failures from `send`, `receive`, `call`, and
`send_streaming` operations, including a frame rejected by a request hook. It
does not see failures from connecting or from the preamble, because the client
does not exist yet. It does see a `ResponseStream`'s terminal error, as
described below.

Each direction has one hook chain built from two forms. The legacy forms run on
bytes, cannot fail, and cannot see connection state:

- `before_send` is `Fn(&mut Vec<u8>)`, invoked after serialization and before
  framing.
- `after_receive` is `Fn(&mut bytes::BytesMut)`, invoked after de-framing and
  before deserialization.

The contextual forms, `try_before_send` and `try_after_receive`, receive an
[`OutboundFrameContext`](https://docs.rs/wireframe/latest/wireframe/client/struct.OutboundFrameContext.html)
or
[`InboundFrameContext`](https://docs.rs/wireframe/latest/wireframe/client/struct.InboundFrameContext.html)
and return `Result<(), ClientHookError>`. A context exposes `origin()`,
`direction()`, `correlation_id()`, `state()`, `state_mut()`, `payload()`, and a
mutable payload accessor. `state()` is the value returned by
`on_connection_setup`, or `None` when no setup handler is registered, so a hook
no longer needs to capture a separate shared handle for negotiated state.

Both forms share one chain per direction and run in registration order. The
hooks are synchronous, so a legacy hook that needs mutable state captures an
`Arc`; a contextual hook can mutate the setup state through `state_mut()`.

<!-- tested-example: guide-client-hooks -->
```rust,no_run
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use wireframe::client::{ClientHookError, WireframeClient};

struct Session {
    requests: AtomicUsize,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let sent = Arc::new(AtomicUsize::new(0));
    let received = Arc::new(AtomicUsize::new(0));
    let (sent_counter, received_counter) = (Arc::clone(&sent), Arc::clone(&received));

    let client = WireframeClient::builder()
        .on_connection_setup(|| async {
            Session {
                requests: AtomicUsize::new(0),
            }
        })
        .on_connection_teardown(|session: Session| async move {
            println!("session ended after {} requests", session.requests.load(Ordering::SeqCst));
        })
        .on_error(|error| {
            let message = error.to_string();
            async move { eprintln!("client error: {message}") }
        })
        .before_send(move |_bytes: &mut Vec<u8>| {
            sent_counter.fetch_add(1, Ordering::SeqCst);
        })
        .after_receive(move |_bytes: &mut bytes::BytesMut| {
            received_counter.fetch_add(1, Ordering::SeqCst);
        })
        .try_before_send(|ctx| {
            if let Some(session) = ctx.state_mut() {
                session.requests.fetch_add(1, Ordering::SeqCst);
            }
            if ctx.payload().is_empty() {
                return Err(ClientHookError::new("empty requests are not allowed"));
            }
            Ok(())
        })
        .try_after_receive(|ctx| {
            if ctx.state().is_none() {
                return Err(ClientHookError::new("connection state is unavailable"));
            }
            Ok(())
        })
        .connect("127.0.0.1:7878".parse()?)
        .await?;

    client.close().await;
    Ok(())
}
```

These are the exact covered paths:

| Origin                               | When it runs                                                                                                                                                                    |
| ------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `FrameOrigin::Request`               | `send`, `send_envelope`, `call`, `call_correlated`, the request in `call_streaming`, and each transport fragment of a fragmented request.                                       |
| `FrameOrigin::StreamChunk { index }` | Every frame emitted by `send_streaming` or `send_streaming_with_header`, including the first. `index` is zero-based and counts frames already written in the current operation. |
| `FrameOrigin::Response`              | `receive`, `receive_envelope`, `call`, and `call_correlated`.                                                                                                                   |
| `FrameOrigin::StreamResponse`        | Every frame read by `ResponseStream`, including the terminator. The context's `correlation_id()` is the identifier the request expects.                                         |

The preamble is not hooked. Frames written or read during the preamble exchange
never reach either chain.

Rejecting a frame returns `ClientHookError` from the hook. The caller receives
[`ClientError::HookRejected`](https://docs.rs/wireframe/latest/wireframe/client/enum.ClientError.html)
carrying the origin and the hook's own error, and the error hook runs exactly
once before the rejection is returned. The connection must not be reused after
a hook rejection: `ClientError::should_recycle_connection()` returns `true` for
every rejection. An earlier hook in the chain may have changed the connection
state, or state captured in its closure, and the client cannot prove that the
peer observed the same state. A later `StreamChunk` also leaves a partial body
on the wire, and any inbound `Response` or `StreamResponse` has already
consumed a frame.

A pooled client acts on that classification and discards the socket. A direct
client is not closed automatically, so its caller must close and reconnect
before sending again; reconnecting does not reset state captured in a hook
closure.

Recycling rebuilds only the state produced by `on_connection_setup`: the next
connection reruns the setup handler. The hook chain itself is registered once
on the builder and shared by every connection, so state captured inside a hook
closure survives recycling and is never reset by the client. A hook that keeps
protocol state, such as a signing sequence, must therefore do one of the
following:

- Keep that state in the connection state `C`, which a rejection discards and
  setup rebuilds. This is the only option that resynchronizes a new connection.
- Register a validating hook before the hook that advances the state. Ordering
  prevents a speculative mutation for the rejected frame, but it does not
  restore a captured sequence that already advanced on an earlier successful
  frame, and a replacement peer may restart that sequence at zero.
- Restore the rejected frame's changes before returning `Err`. Like ordering,
  this limits the blast radius of one rejection; it is not reconnection
  recovery.

When a new connection starts, captured state must either be connection-owned or
be explicitly resynchronized with the peer; neither ordering nor rollback does
that. A hook that mutates captured state and then returns `Err` leaves that
state advanced; the client does not roll it back.

Registering `on_connection_setup` changes the connection state type. Legacy
hooks survive the change in registration order; contextual hooks registered for
the previous state type are dropped, because their signatures name that type.
Register `try_before_send` and `try_after_receive` after the setup handler. The
client also exposes
[`connection_state`](https://docs.rs/wireframe/latest/wireframe/client/struct.WireframeClient.html)
and `connection_state_mut` so application code can read or update the same
state outside a hook.

When a response stream (`ResponseStream` or `RoutedResponseStream`) ends in an
error, it invokes the error hook and yields the error only after the handler
completes. Dropping the stream before then cancels the notification. A mapper
error raised by `typed_with` is outside the transport stream and does not
invoke the error hook.

### Tracing the client

The client emits `tracing` spans around connection and message operations:
`INFO` for `connect` and `close`, and `DEBUG` for `send`, `receive`, `call`, and
`call_streaming`. `send_streaming` and `receive_streaming` create no spans.
Without a subscriber these cost next to nothing:

<!-- tested-example: guide-client-tracing -->
```rust,no_run
use tracing::Level;
use wireframe::client::{TracingConfig, WireframeClient};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = TracingConfig::default()
        .with_all_levels(Level::TRACE)
        .with_connect_timing(true)
        .with_call_timing(true);

    let client = WireframeClient::builder()
        .tracing_config(config)
        .connect("127.0.0.1:7878".parse()?)
        .await?;
    client.close().await;
    Ok(())
}
```

With timing enabled, an operation emits a `DEBUG` event carrying `elapsed_us`,
on success and on failure. For `call_streaming`, that time ends when the
request has been written, not when the stream ends. Streams also emit
`stream.frames_received` per frame, and `stream.frames_total` when a terminator
arrives.

### Sending large bodies

`send_streaming` sends a body as many frames, prepending your protocol's header
to each chunk:

<!-- tested-example: guide-client-send-streaming -->
```rust,no_run
use std::time::Duration;

use wireframe::client::{SendStreamingConfig, WireframeClient};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut client = WireframeClient::builder()
        .connect("127.0.0.1:7878".parse()?)
        .await?;

    let header = [0xCA, 0xFE, 0xBA, 0xBE];
    let body = vec![0_u8; 4096];
    let config = SendStreamingConfig::default()
        .with_chunk_size(512)
        .with_timeout(Duration::from_secs(5));

    let outcome = client.send_streaming(&header, &body[..], config).await?;
    println!("sent {} frames", outcome.frames_sent());
    Ok(())
}
```

Without `with_chunk_size`, chunks fill the codec's `max_payload_length` less
the header, and an oversized chunk is clamped to that. A chunk size of zero, or
a header at least as long as `max_payload_length`, returns `InvalidInput`. On
the default codec `max_payload_length` is `max_frame_length`, unless the length
prefix cannot declare that much: a two-byte prefix caps the budget at 65,535
bytes whatever limit you configure. `with_timeout` bounds the whole operation.
On expiry you get `ClientError::Wireframe(WireframeError::Io(_))` with kind
`TimedOut`, and frames already sent remain sent, so assume partial success. The
write side is then shut down, so do not reuse that connection.

When the header varies per chunk, `send_streaming_with_header` calls a
generator once for each emitted chunk. It receives a `ChunkInfo` carrying the
zero-based index, the chunk length, and whether this chunk is final; the
lookahead read that decides `is_last` is inside the same timeout. Declare the
largest header the generator can produce with `with_max_header_len`; the chunk
size is the codec payload budget less that declaration. A generated header
longer than the declaration, or a frame larger than the budget, is rejected
before that frame is written.

<!-- tested-example: guide-client-streaming-header -->
```rust,no_run
use wireframe::client::{ChunkInfo, SendStreamingConfig, WireframeClient};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut client = WireframeClient::builder()
        .connect("127.0.0.1:7878".parse()?)
        .await?;

    // A four-byte big-endian length and a one-byte final-fragment flag.
    let mut header_for = |info: ChunkInfo| {
        let len = u32::try_from(info.len()).unwrap_or(u32::MAX);
        let mut header = Vec::with_capacity(5);
        header.extend_from_slice(&len.to_be_bytes());
        header.push(u8::from(info.is_last()));
        header
    };

    let body = vec![0_u8; 4096];
    let config = SendStreamingConfig::default()
        .with_chunk_size(512)
        .with_max_header_len(5);
    let outcome = client
        .send_streaming_with_header(&mut header_for, &body[..], config)
        .await?;
    println!("sent {} frames", outcome.frames_sent());
    Ok(())
}
```

### Reading streamed replies

A server reply can span many frames, ending in a terminator. Teach the client
to recognize yours by overriding `Packet::is_stream_terminator`. **The bundled
`Envelope` has no terminator**, so a stream of `Envelope` values only ends when
the connection does, with an `UnexpectedEof` error.

`call_streaming` sends a request and returns a `ResponseStream`:

<!-- tested-example: guide-client-call-streaming -->
```rust
use futures::{SinkExt, StreamExt};
use tokio::net::TcpListener;
use tokio_util::codec::{Framed, LengthDelimitedCodec};
use wireframe::{
    app::{Packet, PacketParts},
    client::WireframeClient,
    correlation::CorrelatableFrame,
    message::Message,
};

/// An envelope whose message ID 0 means "end of stream".
#[derive(bincode::Encode, bincode::BorrowDecode)]
struct Row {
    id: u32,
    correlation_id: Option<u64>,
    payload: Vec<u8>,
}

impl CorrelatableFrame for Row {
    fn correlation_id(&self) -> Option<u64> { self.correlation_id }

    fn set_correlation_id(&mut self, id: Option<u64>) { self.correlation_id = id; }
}

impl Packet for Row {
    fn id(&self) -> u32 { self.id }

    fn into_parts(self) -> PacketParts {
        PacketParts::new(self.id, self.correlation_id, self.payload)
    }

    fn from_parts(parts: PacketParts) -> Self {
        Self {
            id: parts.id(),
            correlation_id: parts.correlation_id(),
            payload: parts.into_payload(),
        }
    }

    fn is_stream_terminator(&self) -> bool { self.id == 0 }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // To keep the wire format in plain sight, this stand-in for a server speaks
    // the same framing with plain Tokio.
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    tokio::spawn(async move {
        let (socket, _) = listener.accept().await.expect("a connection");
        let mut framed = Framed::new(socket, LengthDelimitedCodec::new());
        let bytes = framed.next().await.expect("a request").expect("a frame");
        let (request, _) = Row::from_bytes(&bytes).expect("a valid request");
        for (id, body) in [(1, "first"), (1, "second"), (0, "")] {
            let row = Row {
                id,
                correlation_id: request.correlation_id,
                payload: body.as_bytes().to_vec(),
            };
            let encoded = row.to_bytes().expect("a row encodes");
            framed
                .send(bytes::Bytes::from(encoded))
                .await
                .expect("the client is listening");
        }
    });

    let mut client = WireframeClient::builder().connect(address).await?;
    let request = Row {
        id: 1,
        correlation_id: None,
        payload: vec![],
    };

    let mut rows = client.call_streaming::<Row>(request).await?;
    let mut bodies = Vec::new();
    while let Some(row) = rows.next().await {
        bodies.push(String::from_utf8(row?.payload)?);
    }
    assert_eq!(bodies, ["first", "second"]);
    Ok(())
}
```

If you have already sent the request with `send_envelope`, `receive_streaming`
takes its correlation identifier and returns the same kind of stream. The
stream borrows the client exclusively while it exists. Dropping it releases
that borrow, but does not drain unread response frames. In particular, a later
`call_streaming` can encounter the earlier response's ID-less terminator and
appear to end immediately. Drain the stream through its terminator before
reusing the client. If you abandon the stream, or it yields an error before the
terminator, close the client and reconnect before sending another request.

The stream checks the identifier on every data frame, yielding
`ClientError::StreamCorrelationMismatch` and ending if one differs. A
terminator is accepted when it carries no identifier or the request's own. One
stamped for a different request yields the same error, so a frame meant for
another request cannot pass for a clean ending. Transport and decode failures
arrive as `ClientError::Wireframe`. A
[routed stream](#receiving-server-pushes-on-the-client) applies the same
terminator rules after classifying each frame; frames the classifier calls
unsolicited are routed to the sink instead of ending the stream.

For protocols that interleave data with notices,
`StreamingResponseExt::typed_with` maps each frame to
`Result<Option<Item>, ClientError>`: `Some` yields an item, `None` skips the
frame, and an error ends the stream:

<!-- tested-example: guide-client-typed-with -->
```rust,no_run
use futures::TryStreamExt;
use wireframe::{
    app::{Packet, PacketParts},
    client::{ClientError, StreamingResponseExt, WireframeClient},
    correlation::CorrelatableFrame,
};

#[derive(bincode::BorrowDecode, bincode::Encode)]
struct Frame {
    id: u32,
    correlation_id: Option<u64>,
    payload: Vec<u8>,
}

impl CorrelatableFrame for Frame {
    fn correlation_id(&self) -> Option<u64> { self.correlation_id }

    fn set_correlation_id(&mut self, id: Option<u64>) { self.correlation_id = id; }
}

impl Packet for Frame {
    fn id(&self) -> u32 { self.id }

    fn into_parts(self) -> PacketParts {
        PacketParts::new(self.id, self.correlation_id, self.payload)
    }

    fn from_parts(parts: PacketParts) -> Self {
        Self {
            id: parts.id(),
            correlation_id: parts.correlation_id(),
            payload: parts.into_payload(),
        }
    }

    fn is_stream_terminator(&self) -> bool { self.id == 0 }
}

struct Row(Vec<u8>);

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut client = WireframeClient::builder()
        .connect("127.0.0.1:9000".parse()?)
        .await?;
    let request = Frame {
        id: 1,
        correlation_id: None,
        payload: vec![],
    };

    let rows: Vec<Row> = client
        .call_streaming::<Frame>(request)
        .await?
        .typed_with(|frame| match frame.id {
            1 => Ok(Some(Row(frame.payload))),
            2 => Ok(None), // A progress notice, which this caller ignores.
            other => Err(ClientError::from(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("unexpected frame id {other}"),
            ))),
        })
        .try_collect()
        .await?;

    println!("received {} rows", rows.len());
    Ok(())
}
```

Back-pressure comes from TCP flow control: if you read slowly, the receive
window shrinks and the sender's writes eventually wait. No flow-control
messages are involved.

### Receiving server pushes on the client

A server can push frames that no request asked for. The strict methods do not
classify inbound frames: `call_correlated` rejects a non-reply with
`CorrelationMismatch`, and `call_streaming` ends with
`StreamCorrelationMismatch` on a different identifier. Both consume the
rejected frame and cannot recover it. `call` returns whatever frame arrives
next, so a push is returned as though it were the reply.

The routed operations classify every decoded frame **before** they check its
correlation identifier. A frame the protocol calls unsolicited is delivered to
a caller-owned bounded sink and the operation keeps waiting for its own reply:

- `call_correlated_routed(request, &mut router)` returns the correlated reply.
- `call_streaming_routed(request, &mut router)` returns a
  [`RoutedResponseStream`](https://docs.rs/wireframe/latest/wireframe/client/struct.RoutedResponseStream.html)
  that yields the reply frames in order.

The router owns the classifier and the application side of the bounded channel.
This example runs a scripted server that pushes a notification between the
request and its reply:

<!-- tested-example: guide-client-receiving-pushes -->
```rust
use std::num::NonZeroUsize;

use futures::{SinkExt, StreamExt};
use tokio::net::TcpListener;
use tokio_util::codec::{Framed, LengthDelimitedCodec};
use wireframe::{
    app::Envelope,
    client::{UnsolicitedRouter, WireframeClient},
    correlation::CorrelatableFrame,
    serializer::{BincodeSerializer, Serializer},
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await?;
        let mut framed = Framed::new(socket, LengthDelimitedCodec::new());
        let bytes = framed.next().await.ok_or("the client sent no request")??;
        let (request, _) = BincodeSerializer.deserialize::<Envelope>(&bytes)?;
        for envelope in [
            Envelope::new(7, None, b"news".to_vec()),
            Envelope::new(1, request.correlation_id(), b"pong".to_vec()),
        ] {
            let encoded = BincodeSerializer.serialize(&envelope)?;
            framed.send(bytes::Bytes::from(encoded)).await?;
        }
        Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
    });

    let mut client = WireframeClient::builder().connect(address).await?;
    let (mut router, mut notifications) =
        UnsolicitedRouter::<Envelope>::channel(NonZeroUsize::MIN);
    let request = Envelope::new(1, None, b"ping".to_vec());

    let reply = client.call_correlated_routed(request, &mut router).await?;
    assert_eq!(reply.payload_bytes(), b"pong".as_slice());

    let notification = notifications
        .recv()
        .await
        .ok_or("the push was not routed")?;
    assert_eq!(notification.payload_bytes(), b"news".as_slice());
    server.await??;
    Ok(())
}
```

The bundled `CorrelationClassifier` treats a terminator and a frame carrying
the in-flight identifier as replies, and everything else as unsolicited. That
is not enough when a protocol reuses numeric identifiers: a Hotline-style
notification can carry the same number as the reply that is outstanding. Those
protocols supply a classifier that inspects their own reply marker or message
type instead. Any `FnMut(&P, u64) -> InboundClass` closure is a classifier, so
the protocol decides which frames are replies, which are unsolicited, and which
are protocol control traffic to ignore. A routed stream ends only on a frame
the classifier returns as `InboundClass::Reply`; a protocol that ends streams
with a terminator must classify that terminator as `Reply`, because classifying
it as `Unsolicited` or `Ignore` routes or consumes it and the stream keeps
waiting.

Delivery is bounded and fail-fast. The router uses `try_send`, so a full or
closed sink never blocks the reader. The rejected packet is retained rather
than dropped, the operation returns `ClientError::UnsolicitedSink`, and the
connection is no longer safe to reuse in a pool because a frame left the wire
without reaching the application. Call `UnsolicitedRouter::take_rejected` to
recover the packet, then reconnect. Until that packet is taken, the next routed
operation returns `UnsolicitedSinkError::RejectedPending` without sending
anything. A retained packet alone does not damage the socket; only the `Full`
and `Closed` variants require recycling. A zero-capacity sink is rejected at
construction because `NonZeroUsize` makes it unrepresentable.

A routed stream applies the same delivery rules and adds a fixed per-poll
budget, so a sustained push burst yields to the executor instead of
monopolizing it. See [Reading streamed replies](#reading-streamed-replies) for
the reply rules that apply to frames the classifier chooses as replies.

Routed operations report sink refusals and retained-packet blocks through
`tracing` and `metrics`. A full or closed sink logs a warning with `outcome`,
`correlation_id`, and `frame.bytes`, and a retained packet that blocks the next
operation logs a debug event. The counters
`wireframe_client_unsolicited_outcomes_total` (labelled by `outcome`, one of
`reply`, `unsolicited`, or `ignore`) and
`wireframe_client_unsolicited_sink_failures_total` (labelled by `reason`, one of
`full`, `closed`, or `rejected_pending`) carry fixed labels only. Alert on any
increase in sink failures: every `full` or `closed` frame must be recovered with
`take_rejected()` and the connection recycled.

Routed operations need the client and the router borrowed together, so
`PooledClientLease` does not expose them: a lease checks out a socket for one
operation and returns it before the caller can hold a router across calls. A
lease's split-phase `send_envelope` and `receive_envelope` methods are not a
safe substitute either: `receive_envelope` cannot tell a push from the reply,
and a successful receive releases the lease's reply reservation. Use a dedicated
`WireframeClient` for a connection that must receive pushes.

### Client pools

Enable the `pool` feature to use `connect_pool`. A pool keeps a bounded set of
reusable sockets, each **opened on first use**, so `connect_pool` and `acquire`
can succeed with the server down, and the first operation is what reports it:

<!-- tested-example: guide-client-pool -->
```rust,no_run
use std::time::Duration;

use wireframe::client::{ClientPoolConfig, PoolFairnessPolicy, PoolHandle, WireframeClient};

#[derive(bincode::Encode, bincode::Decode, Debug, PartialEq)]
struct Ping(u8);

#[derive(bincode::Encode, bincode::Decode, Debug, PartialEq)]
struct Pong(u8);

#[tokio::main]
async fn main() -> Result<(), wireframe::client::ClientError> {
    let address = "127.0.0.1:7878".parse().expect("a valid address");
    let pool = WireframeClient::builder()
        .connect_pool(
            address,
            ClientPoolConfig::default()
                .pool_size(2)
                .max_in_flight_per_socket(2)
                .idle_timeout(Duration::from_secs(30))
                .fairness_policy(PoolFairnessPolicy::RoundRobin),
        )
        .await?;

    // A lease suits one piece of work.
    let lease = pool.acquire().await?;
    let pong: Pong = lease.call(&Ping(1)).await?;
    assert_eq!(pong, Pong(1));
    drop(lease);

    // A handle suits a long-lived session that should take fair turns.
    let mut session: PoolHandle<_, _, _> = pool.handle();
    let pong: Pong = session.call(&Ping(2)).await?;
    assert_eq!(pong, Pong(2));

    pool.close().await;
    Ok(())
}
```

Table 11 lists the settings. The `Fifo` fairness policy serves waiting handles
in the order they blocked, whereas `RoundRobin`, the default, rotates among
them. An acquisition on an idle pool is granted directly from the calling task,
but it cannot overtake a handle that is already waiting: when any acquisition
is pending, a new caller joins or awaits the fairness queue instead.

| Setting                    | Default      | Meaning                                                 |
| -------------------------- | ------------ | ------------------------------------------------------- |
| `pool_size`                | 4            | Sockets to maintain.                                    |
| `max_in_flight_per_socket` | 1            | Callers admitted per socket, not parallel writes on it. |
| `max_waiters`              | 64           | Acquisitions that may wait; 0 is treated as 1.          |
| `idle_timeout`             | 600 s        | Replace a socket idle for this long.                    |
| `fairness_policy`          | `RoundRobin` | How blocked handles take turns.                         |

_Table 11: Client pool settings._

Some behaviour worth knowing:

- **Leases forward requests** rather than exposing a client. Socket I/O stays
  serialized per connection. `max_in_flight_per_socket` is an admission budget,
  not parallel writes on one socket; for several outstanding requests on one
  connection, see
  [Native correlation and multiplexed sessions](#native-correlation-and-multiplexed-sessions).
- **Use a lease for split-phase work**, such as `send` followed by `receive`.
  The slot is reserved until `receive` finishes, and calling `call` on that
  lease in between fails and discards the socket. `PoolHandle` does not pin a
  session to one socket, and does not demultiplex responses.
- **Interrupted work discards the socket before reuse**, so a late response
  cannot reach the next caller. This covers a cancelled checked-out operation
  and a lease dropped before its reply was read. Cancelling a checked-out
  operation also clears the lease's pending-response count and releases the
  slot's protocol gate, so the same retained lease and other leases on that
  slot make progress; the replacement socket reruns the preamble and setup
  hooks. The next operation reconnects. Cancelling a checkout blocked while a
  split-phase reply is still pending keeps the socket and its reservation, so
  the lease can still read its reply.
- **Preambles and setup hooks run per socket.** Reuse keeps preamble state, and
  replacing a socket runs them again.
- **Slots rotate.** Each acquisition starts one slot further round and skips
  full slots. If all are full, it waits. A free slot is granted without a
  scheduler round trip unless another acquisition is already in flight.
- **Saturation is immediate.** Once `max_waiters` is reached, `acquire` returns
  `ClientError::PoolSaturated { limit }`. No socket is affected, so retrying
  later is fine.
- **Closing** rejects new acquisitions with `ClientError::PoolClosed`, resolves
  queued ones the same way, and waits for the scheduler task. Existing leases
  are not revoked, and keep their sockets alive until dropped. If the scheduler
  died, you get `ClientError::SchedulerFailed`. Neither error means a socket is
  dirty, and neither is retried automatically.

### Client pool metrics

Table 12 lists the metrics, all with fixed labels, so they never identify slots
or callers.

| Metric                                               | Kind      | Labels and meaning                                                                                                                                                |
| ---------------------------------------------------- | --------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `wireframe_pool_acquisitions_total`                  | Counter   | `mode` (`immediate`, `permit_race`), `outcome` (`granted`, `exhausted`, `shutdown`, `error`). `immediate` counts a caller-side probe or the actor's inline sweep. |
| `wireframe_pool_permit_races_started_total`          | Counter   | A blocked race began, because every slot was busy.                                                                                                                |
| `wireframe_pool_permit_races_total`                  | Counter   | `outcome` (`granted`, `shutdown`, `error`, `cancelled`).                                                                                                          |
| `wireframe_pool_permit_race_duration_seconds`        | Histogram | Time spent blocked, by the same `outcome`.                                                                                                                        |
| `wireframe_pool_connection_discards_total`           | Counter   | Sockets discarded, by `reason`. Watch this for socket churn.                                                                                                      |
| `wireframe_pool_scheduler_failures_total`            | Counter   | Abnormal scheduler exits.                                                                                                                                         |
| `wireframe_pool_bookkeeping_poison_recoveries_total` | Counter   | Recoveries from poisoned internal locks.                                                                                                                          |

_Table 12: Client pool metrics._

A rising `exhausted` rate means work is arriving faster than permits can serve
it. Dropping your own `acquire()` future does not end a race, which still
records `granted`, so `cancelled` appears only when a pool and all its handles
are dropped without `close()` in the middle of a race. Compare started and
finished races to find any that stay active.
`wireframe_pool_permit_races_total{outcome="granted"}` counts only blocked
races that obtained a permit. A fast-path probe does not start or finish a
race. A probe that loses its post-probe re-check returns its permit and still
increments
`wireframe_pool_acquisitions_total{mode="immediate",outcome="granted"}`. That
counter also includes the scheduler's inline grants, so it does not count
leases delivered to callers.

## Streaming responses and server pushes

A request does not have to produce exactly one frame, and a server does not
have to wait to be asked. This section covers replies made of many frames,
frames the server sends unprompted, and what happens when a frame cannot be
decoded.

For large uploads, see
[streaming request body consumption](#streaming-request-body-consumption).

### Response-producing routes

`route_response` registers a handler that returns a `Response`. Table 13 lists
what that can be.

| Variant                 | Sends                                               |
| ----------------------- | --------------------------------------------------- |
| `Response::Single`      | One frame.                                          |
| `Response::Vec`         | Each frame in the vector.                           |
| `Response::Empty`       | Nothing.                                            |
| `Response::Stream`      | Each frame a stream yields, then your terminator.   |
| `Response::MultiPacket` | Each frame sent to a channel, then your terminator. |

_Table 13: The kinds of response._

For a handler that only computes a reply, this takes less code than middleware:

<!-- tested-example: guide-response-route -->
```rust
use std::sync::Arc;

use wireframe::{
    app::{Envelope, ResponseHandler, WireframeApp},
    client::WireframeClient,
    response::Response,
    server::WireframeServer,
};

const SUM: u32 = 1;

fn sum() -> ResponseHandler<Envelope> {
    Arc::new(|request: &Envelope, _| {
        let total = request.payload_bytes().iter().copied().fold(0, u8::wrapping_add);
        Box::pin(async move { Response::Single(Envelope::new(SUM, None, vec![total])) })
    })
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let app: WireframeApp = WireframeApp::new()?.route_response(SUM, sum())?;
    let server = WireframeServer::from_app(app).bind("127.0.0.1:0".parse()?)?;
    let address = server.local_addr().expect("a bound server has an address");
    let shutdown = server.spawn().await?;

    let mut client = WireframeClient::builder().connect(address).await?;
    let request = Envelope::new(SUM, None, vec![1, 2, 3]);
    let response: Envelope = client.call_correlated(request).await?;
    assert_eq!(response.payload_bytes(), [6]);

    client.close().await;
    shutdown.stop();
    shutdown.drained().await?;
    Ok(())
}
```

A `route_response` handler's future may borrow the request. Frames are
`Envelope` values whatever request type you use. Each inherits the request's
correlation identifier; a frame that names a different one is overwritten, with
a warning. If the request has none, frames keep their own.

A streamed reply ends on the wire only if your protocol says how. Install a
`WireframeProtocol` whose `stream_end_frame` returns a terminator, or a client
will wait for one that never comes. `async-stream` is a convenient way to write
the stream, and goes in your own dependencies:

<!-- tested-example: guide-response-route-stream -->
```rust
use std::sync::Arc;

use bytes::Bytes;
use wireframe::{
    app::{Envelope, ResponseHandler, WireframeApp},
    codec::{FrameCodec, LengthDelimitedFrameCodec},
    hooks::{ConnectionContext, WireframeProtocol},
    response::{FrameStream, Response},
    serializer::{BincodeSerializer, Serializer},
};

const ROWS: u32 = 1;
const END_OF_STREAM: u32 = 0;

struct Rows;

impl WireframeProtocol for Rows {
    type Frame = Bytes;
    type ProtocolError = ();

    fn stream_end_frame(&self, _context: &mut ConnectionContext) -> Option<Bytes> {
        // A terminator is a complete codec frame, because it is written as it is.
        let end = Envelope::new(END_OF_STREAM, None, vec![]);
        let payload = BincodeSerializer.serialize(&end).ok()?;
        Some(LengthDelimitedFrameCodec::new(1024).wrap_payload(Bytes::from(payload)))
    }
}

fn rows() -> ResponseHandler<Envelope> {
    Arc::new(|_request: &Envelope, _| {
        Box::pin(async {
            let frames: FrameStream<Envelope, ()> = Box::pin(async_stream::try_stream! {
                for row in ["first", "second"] {
                    yield Envelope::new(ROWS, None, row.as_bytes().to_vec());
                }
            });
            Response::Stream(frames)
        })
    })
}

fn main() -> wireframe::Result<()> {
    let app: WireframeApp = WireframeApp::new()?.route_response(ROWS, rows())?;
    let _app = app.with_protocol(Rows);
    Ok(())
}
```

A client reads this with [`call_streaming`](#reading-streamed-replies). Some
behaviour to rely on:

- **Replies are serial.** A connection finishes one reply before it dispatches
  the next request. At most one further request is read ahead.
- **Back-pressure reaches the producer.** Each write is awaited before the
  stream is polled again, so a slow peer slows the stream, and a bounded
  channel makes its senders wait.
- **The terminator is not stamped.** It skips fragmentation and serialization,
  and keeps whatever correlation identifier you gave it. `before_send` still
  sees it, and may change it. A client rejects a terminator whose identifier
  differs from the request's, so leave it without an identifier unless you can
  derive the request's own. `stream_end_frame` receives only a
  `ConnectionContext`, which carries no correlation, so a prepared server
  connection needs an ID-less terminator.
- **A protocol error ends the connection.** If the stream yields one, no
  terminator is sent. `handle_error` receives the error when the raised value
  has the installed protocol's `ProtocolError` type, which may be
  [typed](#typed-protocol-errors), or when the protocol declares
  `ErasedProtocolError` and so accepts them all. Any other value skips the hook.
- **A silent producer is bounded once the peer cannot be observed.** After the
  peer closes its sending half, or a further request has been read ahead, each
  wait for the next frame is limited to 30 seconds. On expiry the reply is
  cancelled without a terminator, and the connection closes.

Middleware wraps these routes too, but the reply travels separately from the
response bytes. `frame()` is therefore empty after the handler runs, and
editing it changes nothing. Middleware that answers without calling the
handler, or returns a new `ServiceResponse`, replaces the whole reply.

### Building streams and channels

`into_stream` turns any `Response` into a `FrameStream`, which is also a handy
way to test a producer by itself:

<!-- tested-example: guide-response-stream -->
```rust
use async_stream::try_stream;
use futures::TryStreamExt;
use wireframe::response::{FrameStream, Response};

#[derive(Debug, PartialEq)]
struct Frame(u32);

#[tokio::main]
async fn main() {
    let frames: FrameStream<Frame> = Box::pin(try_stream! {
        for value in 0..3 {
            yield Frame(value);
        }
    });
    let response = Response::Stream(frames);

    let collected: Vec<Frame> = response.into_stream().try_collect().await.expect("frames");
    assert_eq!(collected, [Frame(0), Frame(1), Frame(2)]);
}
```

`Response::with_channel` returns a sender and a `Response::MultiPacket`. The
sender waits for room in the channel, which bounds the producer against
whatever is consuming the response. Dropping the last sender ends it:

<!-- tested-example: guide-response-channel -->
```rust
use futures::TryStreamExt;
use wireframe::response::Response;

#[derive(Debug, PartialEq)]
struct Vertex(u32);

#[tokio::main]
async fn main() {
    let (sender, response) = Response::<Vertex>::with_channel(2);

    let producer = tokio::spawn(async move {
        for value in 1..=5 {
            if sender.send(Vertex(value)).await.is_err() {
                return; // The receiver has gone, so stop producing.
            }
        }
    });

    let frames: Vec<Vertex> = response.into_stream().try_collect().await.expect("frames");
    producer.await.expect("the producer finished");
    assert_eq!(frames.len(), 5);
}
```

`Response`, `FrameStream`, and `ConnectionActor` default their protocol error to
`NoProtocolError`, so name the parameter only when a stream carries protocol
failures of its own. `WireframeError` then distinguishes transport failures
from protocol ones. A `route_response` handler is one such case, and uses `()`.
A `route_fallible_response` handler names the `ProtocolError` of the protocol
installed with `with_protocol`, for [typed errors](#typed-protocol-errors).

### The connection actor

Every server connection owns a private `ConnectionActor`, which merges its
replies and pushes, and you configure it through the application. Drive one
yourself only if you have a transport Wireframe does not manage. `run` then
collects frames into a `Vec`, and it is up to you to write them somewhere, so
back-pressure reaches your socket only if your write path provides it:

<!-- tested-example: guide-connection-actor -->
```rust
use futures::{StreamExt, stream};
use tokio_util::sync::CancellationToken;
use wireframe::{
    app::{Envelope, Packet},
    connection::ConnectionActor,
    push::PushQueues,
};

#[tokio::main]
async fn main() {
    let (queues, handle) = PushQueues::<Envelope>::builder()
        .high_capacity(8)
        .low_capacity(8)
        .build()
        .expect("valid capacities");

    handle.push_low_priority(Envelope::new(30, None, vec![])).await.expect("queued");
    handle.push_high_priority(Envelope::new(10, None, vec![])).await.expect("queued");

    let reply = stream::iter(vec![Ok(Envelope::new(20, Some(1), vec![]))]).boxed();
    let mut actor: ConnectionActor<Envelope, ()> =
        ConnectionActor::new(queues, handle, Some(reply), CancellationToken::new());

    let mut out = Vec::new();
    actor.run(&mut out).await.expect("the actor drains");
    let mut ids: Vec<u32> = out.iter().map(Envelope::id).collect();
    ids.sort_unstable();
    assert_eq!(ids, [10, 20, 30]);
}
```

Pass a `FairnessConfig` to `set_fairness` to stop sustained high-priority
traffic from starving low-priority frames, and call `enable_fragmentation` to
fragment its output, which is the outbound half only. An actor you drive runs
the hooks you give it through `with_hooks`, and differs from a server
connection in one respect: it stamps its terminator with the request's
identifier if you use `set_multi_packet_with_correlation`, and plain
`set_multi_packet` leaves frames with their own. A frame with a different
identifier from the request is overwritten, with a warning.

A multi-packet channel can end as `drained`, `disconnected`, or `shutdown`. The
first two send the terminator through `before_send`. On `shutdown`, the actor
logs the reason and sends none.

`active_connection_count()` counts accepted connections and the actors you
drive, as `wireframe_connections_active` does.

### Server connections and push queues

Every server connection has push queues, so a server can send frames that no
request asked for. The handle for a connection reaches you in two ways: your
protocol receives it in `on_connection_setup`, and a
[session registry](#session-registry) lets any task look it up. The client-side
counterpart is
[Receiving server pushes on the client](#receiving-server-pushes-on-the-client),
which classifies these frames and routes them to the application instead of
mistaking one for a reply:

<!-- tested-example: guide-server-push -->
```rust
use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use wireframe::{
    app::{Envelope, WireframeApp},
    client::WireframeClient,
    codec::{FrameCodec, LengthDelimitedFrameCodec},
    push::PushQueues,
    serializer::{BincodeSerializer, Serializer},
    server::WireframeServer,
    session::SessionRegistry,
};

const NEWS: u32 = 7;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let registry = Arc::new(SessionRegistry::<Bytes>::new());
    let app: WireframeApp = WireframeApp::new()?
        .with_push_queues(PushQueues::<Bytes>::builder().high_capacity(8).low_capacity(32))
        .with_session_registry(Arc::clone(&registry));

    let server = WireframeServer::from_app(app).bind("127.0.0.1:0".parse()?)?;
    let address = server.local_addr().expect("a bound server has an address");
    let shutdown = server.spawn().await?;

    // This client sends nothing. It waits to be told.
    let mut client = WireframeClient::builder().connect(address).await?;
    while registry.active_ids().is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // A push is a codec frame, so serialize the envelope and wrap it.
    let news = Envelope::new(NEWS, None, b"hello".to_vec());
    let payload = Bytes::from(BincodeSerializer.serialize(&news).expect("an envelope encodes"));
    let frame = LengthDelimitedFrameCodec::new(1024).wrap_payload(payload);
    for (_id, handle) in registry.active_handles() {
        handle.push_low_priority(frame.clone()).await?;
    }

    let received: Envelope = client.receive_envelope().await?;
    assert_eq!(received.payload_bytes(), b"hello");

    client.close().await;
    shutdown.stop();
    shutdown.drained().await?;
    Ok(())
}
```

`with_push_queues` takes a template that is cloned for each connection, so each
has its own capacity, rate limit, and dead-letter accounting, and one busy
connection never delays another. A cloned template shares one DLQ sender, so
every connection built from it forwards drops to the same sink. An unusable
template fails when the application is prepared. Pushes are written alongside
replies, and between the frames of a streamed one, with high priority first,
and each passes through `before_send`.

Pushes too large for the codec are refused with `PushError::FrameTooLarge` when
you queue them. A `before_send` hook that enlarges a frame afterwards is not
checked again until the frame is encoded, when it ends the connection.

#### Replies and their follow-ups

The order of an ordinary own-connection push relative to the handler's reply is
**unspecified**. A push queued before the handler next suspends may be written
before the reply, while one queued in the handler's final poll is written after
it, so a protocol must not rely on either order. Ordinary pushes may also be
written between the frames of a streamed reply.

When one request must produce a correlated reply and then frames that carry
their own identifiers, compose them with `Response::with_follow_ups`:

<!-- tested-example: guide-response-follow-ups -->
```rust
use wireframe::{app::Envelope, response::Response};

let reply = Envelope::new(7, None, b"ack".to_vec());
let notice = Envelope::new(7, Some(99), b"logged in".to_vec());
let response: Response<Envelope, ()> =
    Response::Single(reply).with_follow_ups(vec![notice]);

println!("{response:?}");
```

The reply is written first. It inherits the request's correlation identifier,
keeping any identifier the handler supplied when the request has none. A
streamed reply writes its data and its terminator before the follow-ups. Each
follow-up is encoded, fragmented, and passed through `before_send` exactly like
a reply frame, but it keeps the correlation identifier the handler supplied,
including `None`; the request's identifier is never stamped onto it. Follow-ups
are written before `on_command_end` and before the next inbound frame is
dispatched.

A reply that fails or is cancelled writes no follow-ups. Middleware that
returns a fresh `ServiceResponse` discards the composition, in the same way it
discards any other deferred body. Pushes from other tasks may interleave with
the reply and its follow-ups, but only at frame boundaries; a push is never
spliced into the middle of a frame.

A close composes with follow-ups in either order.
`reply.close_after(mode).with_follow_ups(frames)` and
`reply.with_follow_ups(frames).close_after(mode)` both write the reply, then
the follow-ups, then close; the outermost `close_after` wins when both are
given. The close is recorded when the handler publishes its response, so it
still applies if middleware replaces the body.

Without message assembly, `WireframeClient::call_correlated` reads exactly one
physical frame and compares its correlation identifier with the request's. With
assembling enabled it reads one logical message, which may take several
physical frames, before that comparison, so a fragmented reply is not mistaken
for a follow-up. The client does not demultiplex follow-ups: one that carries a
different identifier makes the call return `ClientError::CorrelationMismatch`,
while one that carries the request's identifier is returned as the reply. A
decoding failure is reported before the correlation check. An application that
expects follow-ups must therefore demultiplex them with knowledge of its
protocol. A handler cannot otherwise obtain its own connection's `PushHandle`;
the handle reaches application code through `on_connection_setup` or the
session registry (see [#1014](https://github.com/leynos/wireframe/issues/1014)).

#### Pushes, closing, and shutdown

- **When a client closes cleanly**, the connection tries to write what is
  already queued, high priority first. It does not wait for producers still
  holding a reservation, whose pushes fail with `PushError::Closed`. A write
  that fails, or that the peer accepts nothing of for 30 seconds, abandons the
  frames behind it.
- **When the server stops**, frames not yet written may be discarded, and later
  pushes fail with `PushError::Closed`. While a handler is running, its
  connection accepts pushes until it has delivered one batch, and even those
  may be abandoned if the peer is not reading.
- **When a connection is closed gracefully**, by a
  [close request](#closing-a-connection) or by `stop_with_drain`, the frames
  already queued are written before it closes, as far as the close's deadline
  allows. The lanes are sealed when the connection reaches its next step
  boundary, not at the instant of the request. A push offered in between is
  still subject to the lane's capacity and rate limit; one that is accepted
  joins the frames the drain writes, and one offered after the seal fails with
  `PushError::Closed`.

An accepted push is therefore not a delivery receipt. Acceptance says only that
the frame entered a lane, where it may still be waiting. A close that reports
`CloseOutcome::Flushed` is the later evidence that every accepted frame was
handed to the transport, and that is still not receipt by the peer. If a
message must arrive, the protocol must acknowledge it.

### Push queues

`PushQueues` holds outbound frames at two priorities. Capacities default to 1,
and rate limiting is **on** by default at 100 pushes per second, so configure
both:

<!-- tested-example: guide-push-queues -->
```rust
use tokio::sync::mpsc;
use wireframe::push::PushQueues;

let (dead_letters, _dead_letter_receiver) = mpsc::channel(8);
let (_queues, _handle) = PushQueues::<u8>::builder()
    .high_capacity(8)
    .low_capacity(8)
    .rate(Some(100))
    .dlq(Some(dead_letters))
    .build()
    .expect("valid configuration");

// `unlimited` removes the rate limit.
let (_queues, _handle) = PushQueues::<u8>::builder()
    .high_capacity(8)
    .low_capacity(8)
    .unlimited()
    .build()
    .expect("valid configuration");
```

`build` rejects a zero capacity (`PushConfigError::InvalidCapacity`), and a
rate of zero or above `MAX_PUSH_RATE` (`PushConfigError::InvalidRate`).

A rate of `r` gives one queue pair a budget of `r` pushes per second. The
limiter starts with `r` tokens, adds `r` tokens every second, and caps the pool
at `r`. A producer can therefore send up to `r` frames at once, and each refill
admits up to `r` more, but the refills follow their own schedule rather than a
rolling window: a refusal means that no token is available at that moment. Both
priority lanes, every clone of the handle, and both the awaited and
non-blocking push styles draw on the same budget. Each connection builds its
own queue pair, and so has its own limiter: connections do not share a rate
budget. The limiter governs admission to the queues, not bytes on the wire, so
the connection actor can still drain a backlog in a burst after a stall.

Cloning a queue template clones its dead-letter queue (DLQ) sender too. Every
queue pair built from that template therefore forwards drops to the same sink,
while its capacity, rate budget, and drop accounting remain per connection.

`push_high_priority` and `push_low_priority` wait for channel capacity, then
for the rate limit, holding their reserved slot while they wait. If the
connection closes before the frame is sent, the push returns
`PushError::Closed` and that permit is not refunded. The final closure check
and send are atomic with a close-time drain, so a push that returns `Ok(())` is
one the drain can still take — but only until the close deadline. The write can
still be abandoned when the connection closes or its deadline passes.
`try_push` shares the same limit but never awaits capacity or the rate limiter;
its final send may briefly block while the seal gate is held by another enqueue
or a drain. It checks in the following order:

| Step                   | Check                    | Outcome                                            |
| ---------------------- | ------------------------ | -------------------------------------------------- |
| 1                      | Frame size               | `PushError::FrameTooLarge`                         |
| 2                      | Lane closed              | `PushError::Closed`                                |
| 3, `ReturnErrorIfFull` | Lane full                | `PushError::QueueFull`                             |
| 3, `DropIfFull`        | Lane full                | `Ok(())` after a DLQ handoff, or after a loss      |
| 3, `WarnAndDropIfFull` | Lane full                | Warning, then `Ok(())` after a DLQ handoff or loss |
| 4                      | Lane has room, no permit | `PushError::RateLimited`                           |

_Table 14: `try_push` check order and full-lane policy outcomes._

A full lane spends no rate budget. Under `DropIfFull` or `WarnAndDropIfFull`
the frame is handed to the DLQ if one is configured and its non-blocking send
succeeds, and is otherwise lost. Only `WarnAndDropIfFull` logs the full-lane
refusal; a DLQ that refuses the frame triggers the throttled DLQ warning for
either policy. A rate refusal is not a full lane: it does not apply the drop
policy, does not send to the DLQ, and consumes the frame, so a retry needs a
copy. `wireframe_push_rate_limited_total` counts only these `try_push`
refusals; an awaited push that waits for a permit is not counted.
**`DropIfFull` without a DLQ loses frames, and tells the producer it
succeeded.** `wireframe_push_drops_total` is how you find out.

`try_push` can race with a connection closing while it reserves capacity or
draws a permit: it may then consume a permit or return
`PushError::RateLimited`. A frame it enqueues is eligible for draining, because
the final check and send are atomic with the seal, but the close deadline still
bounds that drain. It is not a delivery receipt: the frame may wait, a
full-lane drop policy can return `Ok(())` without queueing it, and a write may
be abandoned when the connection closes or its deadline passes.

If the DLQ is itself full or closed, a throttled `DLQ dropped frames` warning
reports how many frames were lost since the last report, along with the DLQ's
state and the frame's priority, policy, and Rust type, but never its contents.
`dlq_log_every_n` and `dlq_log_interval` set the cadence. Only frames that the
DLQ accepted reach its receiver, and you must consume them from there to
inspect them.

The loss count saturates at `usize::MAX` rather than wrapping. If a pending
count reaches that limit, the next warning carries `dropped_lower_bound=true`,
and its `dropped=` value means "at least this many" rather than an exact count:
the excess could not be recorded. A saturated count is reported on the next
refusal that the interval or count cadence admits, because cadence decides only
when a report is emitted, not how losses are counted. The push rate limiter is
equally separate: a push refused for rate is never counted as a DLQ loss, and a
DLQ refusal never spends a rate permit.

The older `WireframeApp::with_push_dlq` is deprecated, and its sink receives
nothing. Give the queue template a `dlq` sender instead.

When you own the queues yourself, `PushQueues::recv` always prefers the
high-priority queue, so it can starve the low-priority one. Fairness exists
only inside `ConnectionActor`. `close` releases resources when no actor is
running.

### Compile-time queue and session configuration

All of the queue builder's setters except `dlq` are `const fn`, so a chain can
run inside a `const fn`, although the builder itself is created at run time.
The frame parameter needs only `Send + 'static`:

<!-- tested-example: guide-const-push-builder -->
```rust
use std::time::Duration;

use wireframe::push::PushQueuesBuilder;

const fn configure<F: Send + 'static>(builder: PushQueuesBuilder<F>) -> PushQueuesBuilder<F> {
    builder
        .high_capacity(8)
        .low_capacity(4)
        .rate(Some(64))
        .dlq_log_interval(Duration::from_secs(5))
}

let builder = configure(PushQueuesBuilder::<Vec<u8>>::default());
drop(builder);
```

`ConnectionId::{new, as_u64}`, `LengthDelimitedFrameCodec::max_frame_length`,
`WireframeError::{from_io, from_codec}`, and `WireframeError::is_clean_close`
are `const` too. See also
[Compile-time configuration](#compile-time-configuration).

### Session registry

`SessionRegistry` stores weak references to `PushHandle` values by
`ConnectionId`, so a background task can find a connection without keeping it
alive. Server connections add themselves before `on_connection_setup` runs, and
leave when their task ends, however it ends. Share a registry with
`with_session_registry`, or take the application's own from
`session_registry()` before you hand the application to the server.

Identifiers start at 1, increase, and are never reused. Use the one a
connection publishes, from `ConnectionContext::connection_id` or
`active_handles`, rather than choosing one. If you keep entries of your own,
prefer a separate registry. `insert` returns `false` instead of displacing a
live entry, and `allocate_and_publish` claims an identifier and inserts in one
step. Dead entries are pruned on lookup and by `active_handles`. `prune`
removes them without collecting handles. Its `DashMap` holds per-bucket locks
while it does this, so busy systems may prefer running it from a maintenance
task:

<!-- tested-example: guide-session-registry -->
```rust
use wireframe::{
    push::PushQueues,
    session::{ConnectionId, SessionRegistry},
};

let (queues, handle) = PushQueues::<u8>::builder()
    .high_capacity(1)
    .low_capacity(1)
    .build()
    .expect("valid capacities");

let registry: SessionRegistry<u8> = SessionRegistry::default();
let id = ConnectionId::new(42);
assert!(registry.insert(id, &handle));
assert!(registry.get(&id).is_some());

drop((queues, handle));
assert!(registry.get(&id).is_none(), "a closed connection leaves no handle behind");
```

### Closing a connection

The server can end one connection without waiting for its peer. Four routes
lead to the same close, and each records a request that the connection's own
task carries out:

- **From a handler, for its own connection.** Return the reply wrapped with
  `Response::close_after`. The server writes the reply and then closes, so a
  peer that is reading sees the reply followed by the end of the stream, unless
  the graceful deadline expires first or bytes the server never read make the
  socket reset. This is a normal completion: nothing is logged or counted as an
  error.
- **From any task holding the connection's `PushHandle`.** Call `close` or
  `request_close` on the handle.
- **From any task holding only its `ConnectionId`.** Call `close` or
  `request_close` on the `SessionRegistry`.
- **For every connection at once.** Stop the server with
  [`stop_with_drain`](#shutting-down).

`CloseMode` chooses how the connection ends:

- `CloseMode::Graceful { deadline }` stops reading, lets a handler that is
  already running finish and writes its reply, writes the frames already queued
  on the push lanes, and closes. Requests not yet dispatched are discarded, and
  a push offered once the connection has sealed its lanes fails with
  `PushError::Closed`. The deadline bounds the whole close: when it passes, the
  connection closes as if the request had been immediate.
- `CloseMode::Immediate` cancels the connection's work and closes at once. A
  handler that is still running is dropped, and queued output is discarded.

Operators can observe close traffic through `wireframe_close_requests_total` (by
`mode`), `wireframe_close_outcomes_total` (by `outcome`), and
`wireframe_close_preemptions_total` (by `cause`). A close that preempts a
pending setup counts in the preemption counter exactly as one that preempts the
frame loop, and its debug record names `stage=setup`, the cause, and the
connection identifier.

On both connection paths, a plain worker stop or a stop before a drain deadline
interrupts pending setup with `cause=server_shutdown`. If several signals are
ready together, an expired drain (`server_drain`) takes priority over a close
request (`close_request`), and both take priority over worker cancellation.
Completed setup takes priority over all three. Preempted setup produces no
state, so teardown does not run.

When a graceful close's deadline discards push frames it had accepted, it logs
a warning naming the connection, peer address, number of discarded frames, and
elapsed time.

A task that is not the connection's own pushes a final frame and closes like
this:

<!-- tested-example: guide-close-connection -->
```rust
use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use wireframe::{
    app::WireframeApp,
    client::WireframeClient,
    close::{CloseMode, CloseOutcome},
    codec::{FrameCodec, LengthDelimitedFrameCodec},
    server::WireframeServer,
    session::SessionRegistry,
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let registry = Arc::new(SessionRegistry::<Bytes>::new());
    let app: WireframeApp = WireframeApp::new()?.with_session_registry(Arc::clone(&registry));
    let server = WireframeServer::from_app(app).bind("127.0.0.1:0".parse()?)?;
    let address = server
        .local_addr()
        .ok_or("a bound server has an address")?;
    let shutdown = server.spawn().await?;

    let client = WireframeClient::builder().connect(address).await?;
    tokio::time::timeout(Duration::from_secs(5), async {
        while registry.active_ids().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await?;

    for (id, handle) in registry.active_handles() {
        // What to send before the close is the application's decision.
        let farewell = LengthDelimitedFrameCodec::new(1024).wrap_payload(Bytes::from_static(b"bye"));
        handle.push_high_priority(farewell).await?;
        drop(handle);

        let outcome = registry
            .close(&id, CloseMode::graceful(Duration::from_secs(5)))
            .await?;
        assert_eq!(outcome, CloseOutcome::Flushed);
    }

    drop(client);
    shutdown.stop();
    shutdown.drained().await?;
    Ok(())
}
```

`close` waits until the connection has stopped and released its transport, and
reports how it ended. A registered teardown callback may still be running.
`request_close` records the request and returns at once.

- `CloseOutcome::Flushed` means every frame the connection had accepted was
  handed to the transport before it closed. That is local evidence only: **it
  is not a delivery receipt**. If a message must arrive, the protocol must
  acknowledge it.
- `CloseOutcome::Abandoned` means the connection closed without that evidence:
  the close was immediate, the deadline passed, the transport failed, or the
  connection ended for another reason first.
- `CloseOutcome::AlreadyClosed` means there was nothing to close. Closing a
  connection that has already ended, or an identifier that names none, is a
  reported no-op, never a panic.

Requests are idempotent. A second graceful request neither extends nor shortens
the first deadline, and an immediate request escalates a graceful close that is
still draining. A handle for queues built with `PushQueues::builder`, which no
server connection drives, refuses the request with `CloseError::Unattached`.

A handler closes its own connection by returning the close with its reply:

<!-- tested-example: guide-close-after-reply -->
```rust
use std::{sync::Arc, time::Duration};

use wireframe::{
    app::{Envelope, ResponseHandler, WireframeApp},
    close::CloseMode,
    correlation::CorrelatableFrame,
    response::Response,
};

const LOGOUT: u32 = 9;

fn build_app() -> wireframe::Result<WireframeApp> {
    let logout: ResponseHandler<Envelope> = Arc::new(|request: &Envelope, _| {
        let correlation = request.correlation_id();
        Box::pin(async move {
            Response::Single(Envelope::new(LOGOUT, correlation, b"goodbye".to_vec()))
                .close_after(CloseMode::graceful(Duration::from_secs(5)))
        })
    });
    WireframeApp::new()?.route_response(LOGOUT, logout)
}

fn main() -> wireframe::Result<()> {
    let _app = build_app()?;
    Ok(())
}
```

A graceful deadline given to `close_after` runs from the moment the handler
returns its response and the route service publishes it, so it covers the
reply, any middleware still running after the handler returned, and the drain
behind them. A streamed reply still being written when the deadline passes is
abandoned, and the connection closes at once. If middleware replaces the
response, the close still applies: a graceful close bounds the replacement by
the handler's deadline, and an immediate close is applied after the replacement
is written. A replacement that delivers an immediate close is still bounded by
an earlier route call's graceful deadline, so it cannot outlive the first
request's limit.

Middleware that rebuilds a `ServiceRequest` must carry the connection's close
slot with `ServiceRequest::carry_close_from` before calling the next service.
Without it, the handler's close is lost when the middleware replaces the
response, and the graceful deadline cannot bound waits after the handler.
Forwarding the original request keeps the slot automatically. A connection
scope that reaches middleware in a spawned task is tracked by issue
[#1014](https://github.com/leynos/wireframe/issues/1014).

**A handler must not await `close` on its own connection**: the connection
cannot finish closing while the handler is still running. An immediate request
pre-empts the handler at once, and a graceful request pre-empts it when the
deadline passes, so the await never returns an outcome to the handler; the
connection closes without it. Use `Response::close_after`, or `request_close`,
there. A route registered with `route`, and a streaming route, cannot return a
`Response`. Register the route with `route_response` when its handler must
close the connection.

Wireframe decides nothing about which connection to close, what to send first,
or why. Kicking, banning, idle limits, and farewell messages remain the
protocol's policy; a close is the tool they act with. There is no control over
`SO_LINGER`, and none over whether the socket ends with FIN or a reset. A peer
that has sent bytes the server never read may see a reset in place of a clean
end of stream.

### Codec recovery policies

A decoder failure closes the connection unless you install a
`RecoveryPolicyHook`. With one, you choose what happens to each failure:

<!-- tested-example: guide-recovery-hook -->
```rust
use std::time::Duration;

use wireframe::{
    app::WireframeApp,
    codec::{CodecError, CodecErrorContext, RecoveryConfig, RecoveryPolicy, RecoveryPolicyHook},
};

struct Patient;

impl RecoveryPolicyHook for Patient {
    fn recovery_policy(&self, error: &CodecError, _context: &CodecErrorContext) -> RecoveryPolicy {
        match error {
            CodecError::Protocol(_) => RecoveryPolicy::Quarantine,
            other => other.default_recovery_policy(),
        }
    }

    fn quarantine_duration(&self, _error: &CodecError, _context: &CodecErrorContext) -> Duration {
        Duration::from_secs(5)
    }

    fn on_error(&self, error: &CodecError, context: &CodecErrorContext, applied: RecoveryPolicy) {
        tracing::warn!(%error, peer = ?context.peer_address, ?applied, "undecodable frame");
    }
}

let app: WireframeApp = WireframeApp::new().expect("builder");
let _app = app
    .with_recovery_hook(Patient)
    .recovery_config(RecoveryConfig::default().max_consecutive_drops(3));
```

`Drop` discards the frame and reads on, `Quarantine` pauses before reading on,
and `Disconnect` closes the connection. If you do not override
`recovery_policy`, it uses `default_recovery_policy`, as shown in Table 15.

| Error                          | Default policy |
| ------------------------------ | -------------- |
| `FramingError::OversizedFrame` | Drop           |
| `FramingError::EmptyFrame`     | Drop           |
| Other `FramingError`           | Disconnect     |
| Any `ProtocolError`            | Drop           |
| Any I/O error                  | Disconnect     |
| Any `EofError`                 | Disconnect     |

_Table 15: The policies from `default_recovery_policy`._

Your choice is escalated to `Disconnect` in three cases, because reading on
could not help:

- the failure came from `decode_eof`, so the peer has stopped sending;
- the decoder consumed nothing, so it would fail on the same bytes again; or
- there have been more consecutive drops than `max_consecutive_drops` (10 by
  default), a count that restarts whenever a frame decodes.

The second case means recovery depends on the decoder: it must consume a bad
frame before reporting it. **The built-in codec does not consume an oversized
frame**, so that failure always disconnects.

`on_error` and the metric report the policy that was applied. A failure still
buffered when a connection ends for another reason is reported as `Disconnect`,
without asking the hook for a policy. `CodecErrorContext` carries the peer's
address on a server connection, and its other fields stay empty there. The hook
is shared by every connection, and the pause comes from its
`quarantine_duration`, so `RecoveryConfig::quarantine_duration` has no effect.

## Testing your protocol

Networks deliver bytes in whatever pieces they like, and your tests should too.
There are two places to look:

- **`wireframe::testkit`**, behind the `testkit` feature, holds drivers and
  assertions you can use from the main crate.
- **The `wireframe_testing` crate** adds codec fixtures, an observability
  harness, a client and server pair, and allocation counting. It re-exports the
  testkit, and enables that feature for you.

<!-- tested-example: guide-testing-dependencies -->
```toml
[dev-dependencies]
wireframe = { version = "=0.4.0-alpha1", features = ["testkit"] }
wireframe_testing = "=0.4.0-alpha1"
```

### Partial frames and slow peers

The chunked drivers encode payloads, then write them in pieces as small as one
byte:

<!-- tested-example: guide-testing-partial-frames -->
```rust
use std::{num::NonZeroUsize, sync::Arc};

use wireframe::{
    app::{Envelope, Handler, WireframeApp},
    codec::LengthDelimitedFrameCodec,
    serializer::{BincodeSerializer, Serializer},
    testkit::drive_with_partial_frames,
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let echo: Handler<Envelope> = Arc::new(|_: &Envelope, _| Box::pin(async {}));
    let app: WireframeApp = WireframeApp::new()?.route(1, echo)?;
    let request = BincodeSerializer.serialize(&Envelope::new(1, Some(7), b"hi".to_vec()))?;

    let codec = LengthDelimitedFrameCodec::new(1024);
    let one_byte = NonZeroUsize::new(1).expect("non-zero");
    let replies = drive_with_partial_frames(app, &codec, vec![request.clone()], one_byte).await?;
    assert_eq!(replies, [request]);
    Ok(())
}
```

The slow-I/O helpers pace reads and writes separately, and are designed for
paused Tokio time:

<!-- tested-example: guide-testing-slow-io -->
```rust
use std::{num::NonZeroUsize, sync::Arc, time::Duration};

use wireframe::{
    app::{Envelope, Handler, WireframeApp},
    codec::LengthDelimitedFrameCodec,
    serializer::{BincodeSerializer, Serializer},
    testkit::{SlowIoConfig, SlowIoPacing, drive_with_slow_codec_payloads},
};

#[tokio::main(flavor = "current_thread", start_paused = true)]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let echo: Handler<Envelope> = Arc::new(|_: &Envelope, _| Box::pin(async {}));
    let app: WireframeApp = WireframeApp::new()?.route(1, echo)?;
    let request = BincodeSerializer.serialize(&Envelope::new(1, Some(7), b"slow".to_vec()))?;

    let pace = |bytes: usize| {
        SlowIoPacing::new(NonZeroUsize::new(bytes).expect("non-zero"), Duration::from_millis(5))
    };
    let config = SlowIoConfig::new()
        .with_writer_pacing(pace(8))
        .with_reader_pacing(pace(32))
        .with_capacity(64);

    let codec = LengthDelimitedFrameCodec::new(1024);
    let replies = drive_with_slow_codec_payloads(app, &codec, vec![request.clone()], config).await?;
    assert_eq!(replies, [request]);
    Ok(())
}
```

Small capacities combined with reader pacing make an application's writes hit
back-pressure quickly. Table 16 lists the drivers. Many also have a
`_with_capacity` form, and `_mut` forms that borrow the application.

| Function family                   | From                | Feeds                               | Returns          |
| --------------------------------- | ------------------- | ----------------------------------- | ---------------- |
| `drive_with_partial_frames`       | `testkit`           | Payloads, in chunks                 | Payload bytes    |
| `drive_with_partial_codec_frames` | `testkit`           | Payloads, in chunks                 | Decoded frames   |
| `drive_with_fragments`            | `testkit`           | A payload, fragmented               | Payload bytes    |
| `drive_with_fragment_frames`      | `testkit`           | A payload, fragmented               | Decoded frames   |
| `drive_with_partial_fragments`    | `testkit`           | Fragments, in chunks                | Payload bytes    |
| `drive_with_slow_frames`          | `testkit`           | Pre-framed bytes, paced             | Raw output bytes |
| `drive_with_slow_payloads`        | `testkit`           | Default-framed payloads, paced      | Raw output bytes |
| `drive_with_slow_codec_payloads`  | `testkit`           | Codec payloads, paced               | Payload bytes    |
| `drive_with_slow_codec_frames`    | `testkit`           | Codec payloads, paced               | Decoded frames   |
| `drive_with_codec_payloads`       | `wireframe_testing` | Payloads                            | Payload bytes    |
| `drive_with_codec_frames`         | `wireframe_testing` | Payloads                            | Decoded frames   |
| `prepare_and_drive_with_frames`   | `wireframe_testing` | Raw frames, prepared once           | Raw output bytes |
| `drive_prepared_with_frames`      | `wireframe_testing` | Raw frames, reusing a `PreparedApp` | Raw output bytes |

_Table 16: In-memory test drivers._

`encode_payloads_with_codec`, `decode_frames_with_codec`, and
`extract_payloads` help you compose your own patterns.

To keep driving one application across several calls, or to size the in-memory
duplex stream yourself, use the mutable variants that take `&mut WireframeApp`
and a capacity. `wireframe_testing::drive_with_frame_with_capacity_mut` feeds
one frame and `wireframe_testing::drive_with_frames_with_capacity_mut` feeds
several. Like the other raw-frame drivers, they write your bytes verbatim, so
each frame must already carry the codec's length prefix: four big-endian bytes
for the default `LengthDelimitedFrameCodec`.

### Malformed input

The fixtures in `wireframe_testing` construct raw fixed-header wire bytes
directly, so they can represent data an encoder would refuse to produce:

<!-- tested-example: guide-testing-fixtures -->
```rust
use wireframe::codec::examples::FixedHeaderFrameCodec;
use wireframe_testing::{
    correlated_fixed_header_wire,
    decode_frames_with_codec,
    oversized_fixed_header_wire,
    truncated_fixed_header,
    valid_fixed_header_wire,
};

let codec = FixedHeaderFrameCodec::new(4096);

let wire = valid_fixed_header_wire(b"hello", 7);
assert_eq!(decode_frames_with_codec(&codec, &wire).expect("decodes").len(), 1);

let wire = oversized_fixed_header_wire(4096);
assert!(decode_frames_with_codec(&codec, &wire).is_err());

let wire = truncated_fixed_header();
assert!(decode_frames_with_codec(&codec, &wire).is_err());

let wire = correlated_fixed_header_wire(42, &[b"a", b"b"]);
assert_eq!(decode_frames_with_codec(&codec, &wire).expect("decodes").len(), 2);
```

The others are `valid_fixed_header_frame`, `mismatched_total_size_wire`,
`truncated_fixed_header_payload`, and `sequential_fixed_header_wire`. The old
`*_hotline_*` names remain as deprecated aliases until a later breaking release.

### Asserting on reassembly

`wireframe::testkit::reassembly` offers assertions that return a `Result`
rather than panicking, so the same helper works in `rstest` tests and in
`rstest-bdd` steps:

<!-- tested-example: guide-testing-reassembly -->
```rust
use wireframe::{
    message_assembler::MessageKey,
    testkit::{MessageAssemblySnapshot, TestResult, assert_message_assembly_completed_for_key},
};

fn check(snapshot: MessageAssemblySnapshot<'_>) -> TestResult {
    assert_message_assembly_completed_for_key(snapshot, MessageKey(7), b"done")?;
    Ok(())
}
```

For message assembly, there are `assert_message_assembly_incomplete`,
`_completed`, `_completed_for_key`, `_error`, `_buffered_count`,
`_total_buffered_bytes`, and `_evicted`. For fragments, there are
`assert_fragment_reassembly_absent`, `_completed_len`, `_completed_bytes`,
`_error`, `_buffered_messages`, and `_evicted`. Existing
`wireframe_testing::reassembly` imports keep working.

### Logs and metrics

`ObservabilityHandle` captures logs and metrics in one fixture:

<!-- tested-example: guide-testing-observability -->
```rust
use wireframe_testing::ObservabilityHandle;

let mut observability = ObservabilityHandle::new();
observability.clear();

metrics::with_local_recorder(observability.recorder(), || {
    wireframe::metrics::inc_codec_error("framing", "drop");
});

observability.snapshot();
assert_eq!(
    observability.counter(
        wireframe::metrics::CODEC_ERRORS,
        &[("error_type", "framing"), ("recovery_policy", "drop")],
    ),
    1
);
```

Metrics are captured per thread, so the code under test must run on the same
thread as the handle. In async tests, use
`#[tokio::test(flavor = "current_thread")]`. This needs `metrics` in your own
dev-dependencies.

The assertion helpers `assert_counter`, `assert_no_metric`,
`assert_codec_error_counter`, `assert_histogram_recorded`,
`assert_log_contains`, and `assert_log_at_level` **return a `Result` without
panicking**, so propagate them with `?`, or the test asserts nothing. `counter`,
`counter_without_labels`, and `codec_error_counter` read values from the
latest snapshot.

### A real client and server

`wireframe_testing::client_pair` starts a real `WireframeServer` and a connected
`WireframeClient` over a loopback socket, for tests that need the whole
network path. `echo_app_factory` supplies a ready-made application with route 1
and invocation counting:

<!-- tested-example: guide-testing-pair -->
```rust
use std::sync::{Arc, atomic::AtomicUsize};

use wireframe_testing::{TestResult, echo_app_factory, spawn_wireframe_pair};

#[tokio::main]
async fn main() -> TestResult<()> {
    let counter = Arc::new(AtomicUsize::new(0));
    let mut pair = spawn_wireframe_pair(
        echo_app_factory(&counter),
        |builder| builder.max_frame_length(2048),
    )
    .await?;

    assert!(pair.local_addr().port() > 0);

    pair.shutdown().await?;
    Ok(())
}
```

`pair.client_mut()` gives you the client. `spawn_wireframe_pair_default` uses
default client settings. If the client cannot connect, the server is stopped
and its drain awaited before the client's error is returned, so nothing leaks
into later tests.

### A caller-supplied connector

`wireframe_testing::spawn_wireframe_server_and_connect` composes a ready server
with any protocol-specific client. It accepts a configured but unbound
`WireframeServer` and one asynchronous connector closure. The helper starts the
server, passes the bound loopback address to the connector once, and returns
the running handle and the connector's client together:

<!-- tested-example: guide-testing-connector -->
```rust,no_run
use wireframe::{app::WireframeApp, server::WireframeServer};
use wireframe_testing::{TestResult, spawn_wireframe_server_and_connect};

async fn example() -> TestResult<()> {
    let (mut server, peer) = spawn_wireframe_server_and_connect(
        WireframeServer::new(|| -> WireframeApp { WireframeApp::default() }),
        |addr| async move { Ok(tokio::net::TcpStream::connect(addr).await?) },
    )
    .await?;

    // Use the caller's protocol client here.
    drop(peer);
    server.shutdown().await?;
    Ok(())
}
```

The connector owns the protocol details: it may perform a typed handshake,
build a client through a type-changing builder method, or return a client that
is not a `WireframeClient` at all. The helper adds no lifetime, `Send`,
`Clone`, or teardown bound to the connector or its client. Closing the client
belongs to its owner, which then calls `shutdown().await` on the handle.

If the connector fails, the helper stops the server and awaits its drain before
resolving. A clean drain returns the connector's error unchanged; the wait is
bounded by the server's configured shutdown timeout (five seconds for the
default harness options), and a timed-out drain leaves in-flight work to finish
on its own, returning a `TestError::Msg` that names the connector failure first
and the shutdown failure second. A clean drain keeps the connector's own typed
error, for example `TestError::Client`. Cancelling the helper future while the
connector is still running drops the running handle, which requests shutdown
without waiting; the listener is released once the accept loops exit.

### Counting allocations

`wireframe_testing::benchmark_alloc_support` helps you keep allocation budgets.
Rust permits one `#[global_allocator]` per binary, and a library cannot install
it for you, so a benchmark binary opts in:

<!-- tested-example: guide-allocator -->
```rust
use std::alloc::System;

use wireframe_testing::benchmark_alloc_support::{INSTRUMENTED_SYSTEM, StatsAlloc, count_allocations};

#[global_allocator]
static GLOBAL_ALLOCATOR: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let count = count_allocations(|| {
        let buffer: Vec<u8> = vec![0; 1024];
        std::hint::black_box(buffer.len());
        Ok(())
    })?;
    println!("{count} allocations");
    Ok(())
}
```

`count_allocations` opens a window, runs your closure, and closes the window
even on error. `count_allocations_or_panic` is for binaries that treat a failed
measurement as fatal. `count_allocation_traffic` also reports the bytes
requested, as an `AllocationTraffic`; growing a buffer adds only the growth, so
this does not measure copying. `allocation_count`, `reset_allocation_count`, and
`is_allocation_counting_enabled` work on the current count. Call
`verify_allocation_harness` once before measuring, so that a misconfigured
binary fails rather than recording zeros.

The value includes reallocations, and everything running in the window, such as
the runtime and harness. Compare values across runs of the same binary rather
than treating them as absolute costs.

### Counting copied bytes

The `benchmark-counters` feature counts the payload bytes that Wireframe
copies. It exists for this repository's baselines, and costs an atomic
increment at each copy, so leave it off in applications. With the feature
disabled, the functions in `wireframe::benchmark_counters` remain and report
zero. `snapshot` returns a `CopiedBytes` with four fields, `serialized`,
`handoff`, `framed`, and `deserialized`, and `reset` clears them. The counters
belong to the process, so run one measurement at a time.

The counters see the seams Wireframe owns. They do not see a copy made inside a
caller-supplied encoder, such as the length-prefix copy that `tokio-util`
performs, nor the serializer seam in `send_response_framed` before roadmap item
`11.1.2` moves the recorder. A zero count on such a path means "not measured
here", not "no copy". The acceptance thresholds' T7 entry names the remaining
exceptions.

## Compile-time configuration

Much of the configuration can run in a `const` context, so a value can be
computed by the compiler and checked in a `static` or `const` item. This
matters when a value must exist before `main` runs, and it turns some
configuration mistakes into compile errors. It covers:

- **Application builder.** `WireframeApp::codec`, `fragmentation`,
  `memory_budgets`, and `recovery_config`, plus `Envelope::new` and
  `PacketParts::new`.
- **Codec errors.** `CodecError::is_clean_close`, `error_type`, and
  `default_recovery_policy`, and the `RecoveryConfig` methods
  `max_consecutive_drops`, `quarantine_duration`, and `log_dropped_frames`.
- **Top-level errors.** `WireframeError::from_io`, `from_codec`, and
  `is_clean_close`.
- **Error context.** `CodecErrorContext` with `with_connection_id`,
  `with_peer_address`, and `with_correlation_id`.
- **Codec parameters.** `FixedHeaderFrameCodec::new` and `MysqlFrameCodec::new`.
  Their `max_frame_length` is a trait method, and so stays a run-time read.
- **Message assembly.** `ParsedFrameHeader::new`, `FirstFrameHeader`,
  `FrameHeader`, `MessageKey`, `EnvelopeId`, `CorrelationId`,
  `EnvelopeRouting`, and `AssembledMessage::new`.
- **Requests and middleware.** `RequestParts::new`, `id`, `correlation_id`, and
  `metadata_mut`, as well as `FrameContainer`, `FromFn::new`, `Next::new`, and
  the correlation accessors on `ServiceRequest` and `ServiceResponse`.
- **Connection and queue tuning.** `ConnectionActor::set_fairness` and
  `enable_fragmentation`, and the queue builder setters.
- **Fragment metadata.** Constructors and accessors. `FragmentFrame`,
  `FragmentParts`, and `ReassembledMessage` own `Vec<u8>` values, so these can
  be called in a `const fn`, but generally not from a `const` item.

This example builds a recovery policy, an error context, and a codec, then
asserts on the policy without any run-time call:

<!-- tested-example: guide-const-config -->
```rust
use std::{
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    time::Duration,
};

use wireframe::codec::{
    examples::FixedHeaderFrameCodec,
    CodecError,
    CodecErrorContext,
    EofError,
    RecoveryConfig,
    RecoveryPolicy,
};

const CLEAN_CLOSE: CodecError = CodecError::Eof(EofError::CleanClose);
const RECOVERY_POLICY: RecoveryPolicy = CLEAN_CLOSE.default_recovery_policy();
const IS_CLEAN_CLOSE: bool = CLEAN_CLOSE.is_clean_close();

// `RecoveryConfig::default()` is not a `const fn`, so a const item spells the
// fields out; the builder methods are `const` and chain from there.
const RECOVERY_CONFIG: RecoveryConfig = RecoveryConfig {
    max_consecutive_drops: 0,
    quarantine_duration: Duration::ZERO,
    log_dropped_frames: false,
}
.max_consecutive_drops(3)
.quarantine_duration(Duration::from_secs(5))
.log_dropped_frames(true);

const ERROR_CONTEXT: CodecErrorContext = CodecErrorContext {
    connection_id: None,
    peer_address: None,
    correlation_id: None,
    codec_state: None,
}
.with_connection_id(7)
.with_peer_address(SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 8080)))
.with_correlation_id(9);

const FIXED_HEADER_CODEC: FixedHeaderFrameCodec = FixedHeaderFrameCodec::new(1024);

const _: () = assert!(matches!(RECOVERY_POLICY, RecoveryPolicy::Disconnect));
const _: () = assert!(IS_CLEAN_CLOSE);
```

A `const fn` cannot run a destructor, which sets the main limit.
`CodecErrorContext` holds an `Option<String>`, and `WireframeError` has a
destructor, so a `const fn` may borrow or return these, but it can never drop
one. This is why `from_io` takes its payload by value and returns the result.

Client configuration works the same way. Most builder setters and socket
shorthands are `const`, along with `TracingConfig`'s setters and
`SendStreamingConfig::with_chunk_size` and `with_timeout`:

<!-- tested-example: guide-const-client -->
```rust
use std::time::Duration;

use wireframe::client::{SocketOptions, TracingConfig, WireframeClientBuilder};

const fn configure(
    builder: WireframeClientBuilder,
    socket_options: SocketOptions,
    tracing: TracingConfig,
) -> WireframeClientBuilder {
    builder
        .socket_options(socket_options)
        .tracing_config(tracing)
        .nodelay(true)
        .keepalive(Some(Duration::from_secs(30)))
        .reuseaddr(true)
}

let builder = configure(
    WireframeClientBuilder::new(),
    SocketOptions::default(),
    TracingConfig::default().with_connect_timing(true),
);
drop(builder);
```

Setters that clamp their input, such as `ClientCodecConfig::max_frame_length`,
`ClientPoolConfig::pool_size`, and `idle_timeout`, are ordinary functions, as
is every `Default::default`. `connect` and `connect_pool` perform I/O, so they
stay at run time. `reuseport` exists only on Unix outside Solaris, illumos, and
Cygwin. The trybuild fixtures in `tests/ui/` keep these promises honest.

## Troubleshooting

### My server does not reply as I expect

- **The reply is my own request.** That is the default for `route`, which echoes
  the request's payload. Write the reply in [middleware](#middleware), or use
  [`route_response`](#response-producing-routes).
- **Middleware sees an empty response.** The route uses `route_response`, whose
  reply travels separately.
- **`wrap(from_fn(...))` does not compile.** `wrap` requires a `Transform` that
  outputs a `HandlerService`, [as described here](#what-from_fn-is-for).
- **`WireframeApp::new()` needs type annotations.** Annotate the binding, as in
  `let app: WireframeApp = WireframeApp::new()?;`, so that its default
  parameters apply.
- **My handler will not compile because of a lifetime.** A handler's future
  borrows its arguments. A closure annotated `-> BoxFuture<'static, ()>` no
  longer matches, so write `BoxFuture<'_, ()>` or drop the annotation. A
  handler written as a named function must name the lifetime:
  `fn handle<'r>(request: &'r Envelope, connection: ConnectionView<'r>) ->
  BoxFuture<'r, ()>`.
- **`connection.state::<T>()` returns `None`.** Either no setup hook is
  registered, or `T` is not the type the hook returns. The check is by exact
  type, so `state::<Arc<Session>>()` does not find a `Session`.
- **My hooks, pushes, or registry stopped working.** `with_codec` removes the
  protocol, the push-queue template, and the session registry, so call it first.
- **Fragmentation stopped working.** `buffer_capacity` and `with_codec` clear
  it, so configure it afterwards.
- **`on_eof` never fires.** It needs a decoder that reports truncation as
  `CodecError::Eof`, and does not run for a clean close. See
  [When a peer vanishes mid-frame](#when-a-peer-vanishes-mid-frame).
- **My recovery hook asked for `Drop`, but the connection closed.** The decoder
  probably consumed nothing. See [recovery policies](#codec-recovery-policies).
- **My client is disconnected before it sends anything.** If you configured a
  preamble, the server waits for it under the 10-second
  [preamble deadline](#connection-preambles).
- **I see no warnings.** You need a `log` logger or a `tracing` subscriber, as
  described in [Logs](#logs).
- **Shutdown hangs after the port closes.** `drained()` still waits for
  tracked connection tasks. See [Shutting down](#shutting-down).

### My client gets an error

- **Small requests work and larger ones fail.** Suspect a frame-budget
  mismatch. The client usually reports
  `ClientError::Wireframe(WireframeError::Io(_))`, because the peer closes the
  connection after rejecting the frame. Align
  `ClientCodecConfig::max_frame_length` with the server's `buffer_capacity`.
- **`ClientError::AssemblyTimeout`.** Fragmentation or protocol assembly
  retained a partial past `reassembly_timeout`. The connection is no longer
  reusable, because frames that belonged to the abandoned assembly may still
  arrive. Check that the peer sends every frame and size the timeout for the
  protocol. See [Fragmentation](#fragmentation).
- **`ClientError::PreambleTimeout`.** The handshake stalled before framed
  traffic began. Check that the server actually reads or replies during the
  preamble.
- **`ClientError::PreambleRead(_)`.** Your success callback could not read or
  decode the answer, usually because of a schema mismatch. Check too that it
  returns any leftover bytes it consumed.
- **`ClientError::PreambleEncode(_)`.** Serializing or writing the preamble
  failed. Write failures are wrapped in `bincode::EncodeError`, so they appear
  here too.
- **The wrong protocol is on that port.** A port expecting TLS, Hypertext
  Transfer Protocol (HTTP), or something else usually produces
  `ClientError::Wireframe(WireframeError::Io(_))` after the first request, or a
  decode error if the reply happens to resemble a frame. Check the host and
  port, and remember that built-in client TLS is future work.
- **`CorrelationMismatch` or `StreamCorrelationMismatch`.** The reply did not
  preserve the request's identifier, so check that the server echoes or stamps
  it.
- **My stream never ends.** The bundled `Envelope` has no terminator, so the
  client needs its own type, as
  [Reading streamed replies](#reading-streamed-replies) describes. The server
  needs a protocol with a `stream_end_frame`.
- **Other calls are blocked.** A `ResponseStream` borrows the client
  exclusively until drained or dropped.
- **`connect_pool` succeeded, then the first call failed.** Pool sockets open
  on first use.
- **Transport disconnects.** Treat
  `ClientError::Wireframe(WireframeError::Io(_))` as a network or peer failure,
  and apply your own reconnect or retry policy. To match on these:

<!-- tested-example: guide-client-error-mapping -->
```rust
use wireframe::{
    WireframeError,
    client::{ClientError, ClientProtocolError},
};

fn describe(error: &ClientError) -> String {
    match error {
        ClientError::Wireframe(WireframeError::Io(error)) => format!("transport failure: {error}"),
        ClientError::Wireframe(WireframeError::Protocol(ClientProtocolError::Deserialize(error))) => {
            format!("decode failure: {error}")
        }
        other => format!("other client error: {other}"),
    }
}
```

## Where to go next

- The [API reference](https://docs.rs/wireframe) documents every public type.
- The `examples/` directory has complete programs, which the
  [README](../README.md#examples) lists.
- The [design document](rust-binary-router-library-design.md) explains the
  architecture and why.
- The [`wireframe_testing` guide](wireframe-testing-crate.md) goes deeper on
  test helpers.
- The
  [production resilience guide](hardening-wireframe-a-guide-to-production-resilience.md)
  covers hardening.
- The [developers' guide](developers-guide.md) is the place to start
  contributing, and the [roadmap](roadmap.md) shows what is coming.
