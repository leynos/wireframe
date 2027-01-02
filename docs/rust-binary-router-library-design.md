# Design of Wireframe, a Rust router for binary protocols

## 1. Introduction

Wireframe lets a Rust application implement a binary protocol that its peers
already speak. Today the packet path selects a frame envelope codec and routes
decoded envelopes by numeric identifier. A proposed declarative path would let
developers declare ordinary fields and bind operations to typed handlers. The
[terms of reference](terms-of-reference.md) define the goal.
[Proposed ADR 0033](adrs/adr-0033-native-wire-contract.md) identifies the
earlier assumptions that apply only to the existing packet path.

## 2. Evidence

Use independent request and reply bytes to test interoperability. Inspect the
application code too. A solution that requires a handwritten read and write per
ordinary field still misses the goal even if every byte matches.

## 3. Alternatives

The [protocol survey](wire-protocol-gap-analysis-survey.md) records where the
existing implementation requires a second envelope. An object format can serve
peers that specify it. The general case needs a way to express the peer's
layout independently of the chosen implementation library.

## 4. Wireframe library design

### 4.1. Core Philosophy and Design Goals

Preserve the protocol's representation, reduce repeated parsing code and bound
the resources held on behalf of each peer. Keep the transport, framing and
typed message contracts independently replaceable.

### 4.2. High-Level Architecture

The transport moves bytes. The codec recognizes frame boundaries and retains
native metadata. The adapter interprets the session and decides whether to
dispatch, assemble more input or handle a control frame. A handler receives a
validated request. The adapter uses the completion and its own reply context to
construct any required outbound frames.

### 4.3. Frame Definition and Processing

A codec may delimit a fixed-size record, inspect a length or find a delimiter.
The protocol determines how to handle incomplete input.
[Frame metadata](frame-metadata.md) explains the existing packet path.
[RFC 0006][layout-frame] describes the proposed framing primitives.

#### 4.3.1 Packet abstraction

The existing router uses `Packet`, `PacketParts` and the default `Envelope`.
Its numeric identifiers and optional correlation field limit the protocols it
can represent directly. Keep native metadata intact even when it has no
equivalent in those types.

### 4.4. Message Serialization and Deserialization

The conversion of frame payloads to and from Rust types is a critical source of
complexity that "wireframe" aims to simplify.

#### Declarative decoding of specified protocols

**Proposal, 23 December 2026.** This proposal applies
[terms of reference v0.1](terms-of-reference.md) G1–G3 and C1–C2 to the
[phase 21 roadmap](roadmap.md).

Today [inbound dispatch](../src/app/inbound_handler/core.rs) extracts a payload
and calls `parse_envelope`. A custom frame can therefore carry the right header
yet still need a second representation. The proposed path combines
[pluggable codecs][layout-codec] and [message adapters][layout-msg] with the
[native adapter proposal][layout-native]. It adds typed dispatch without
reviving the extractors removed by [ADR 017][layout-old].

1. The selected envelope codec delimits a bounded native frame and preserves
   its metadata. It owns incomplete input and framing recovery. A complete
   frame may already contain a typed value. Never require a second parse.
2. The adapter selects the operation from native metadata and session state.
   For a fragmented logical message, perform bounded assembly before decoding
   fields that span fragments. A streaming operation may instead declare its
   own bounded units. Admit semantic work before running it. Metadata parse
   failures are terminal by default. A serializer may return
   `ParseFailureDisposition::Fallback` for a recoverable fast-path failure to
   request full deserialization. Resource-limit refusals stay terminal.
3. A declaration maps fields to Rust types. It can obtain a discriminant
   from the header, a count from an earlier field or a version from typed
   session context. Validate counts and reserve capacity before allocation.
   Account for the exact input consumed. Reject unexpected trailing data within
   the declared unit while leaving the next frame untouched.
4. Bind the operation to a request and permitted completion at registration.
   A mismatched handler or reply must fail to compile. Reject invalid values
   before invoking the handler. Keep the [connection view][layout-view]
   available. The adapter owns the native reply context and settles it once on
   completion or cancellation. A local ticket never replaces a wire key.
5. Encode a permitted completion into the protocol's outbound frame type.
   Inbound and outbound layouts may differ. Control frames and operations with
   no reply need no fabricated application response.

For example, a Modbus TCP codec retains transaction and unit identifiers. The
function code selects the request layout. A read request carries a starting
address and quantity, whereas its successful reply carries a byte count and
values. The handler supplies the result. The adapter restores the identifiers
without asking the handler to reconstruct the header.

Borrowed inspection ends before asynchronous dispatch. Handler work owns the
request. The driver owns the opaque reply context and settles it once. Follow
the [dispatch contract](rfcs/rfc-0003-native-message-adapter-boundary.md) and
the copy criteria in
[ADR 0030](adrs/adr-0030-removal-criteria-for-the-serializer-materialization.md)
for the shared and encoded paths. Shared slices retain the backing
allocation's reservation until the last owner releases it. Distinguish framing,
layout, limit and application errors. A resource refusal is terminal for that
decode. Follow [RFC 0006][layout-frame] and [RFC 0007][layout-budget] for
recovery, admission and ownership.

Wireframe owns the public declarations, typed context and error semantics.
Compare Deku, binrw, bin-proto and wire-rs with a small generated reader on the
same fixtures. Record how much field code consumers must write, where limits
apply, what each path copies and which types appear in public signatures. Keep
custom field readers and writers under the same bounds. Record the choice of
derive strategy and implementation in an architectural decision record after
the comparison. The
[ADR 0030 addendum](adrs/adr-0030-removal-criteria-for-the-serializer-materialization.md#addendum-2026-12-28)
permits guarded private Deku layouts for review. Production backend selection
and public macro syntax remain open. See the proposed
[bounded typed layouts contract](adrs/adr-0034-bounded-typed-layouts.md) and
[supported declaration and resource contract](typed-layouts.md).

#### Protocol conformance cases

Use [RFC 0008][layout-test] to publish the supported subset, specification
revision, provenance, expected values and independent reply bytes for each
case. A round trip between two copies of the implementation cannot establish
interoperability.

- **Hotline.** Decode a native 20-byte header, a tagged field and a message
  split across frames. Preserve the transaction token, reply type and status.
- **Modbus TCP.** Verify the read exchange above and an exception reply.
  Vary identifiers independently and verify network byte order.
- **PostgreSQL.** Distinguish startup from tagged traffic and select the
  valid message layout for the session phase.
- **MySQL.** Decode a three-byte packet length and a capability-dependent
  field. Check both presence and absence without shifting the next field.
- **Domain Name System (DNS).** Decode packed flags and a compressed name.
  Bound name traversal within the original message and check the cursor after
  the name. Document which rule needs a custom reader and why.

The first two cases must use the same public interfaces without compulsory
bincode, Serde, a replacement serializer, backend types or an intermediate
`Envelope`. Test both directions, failing registrations, split and coalesced
input, invalid fields and cancellation with retained data. Check configured
limits immediately below, at and above each boundary. Inspect the consumer
dependency graph and generated interfaces as well as executing the fixtures.
The remaining cases test assumption A1 without committing to full servers.

[layout-codec]: adrs/adr-0004-pluggable-protocol-codecs.md
[layout-msg]: adrs/adr-0005-serializer-abstraction-beyond-bincode.md
[layout-native]: rfcs/rfc-0003-native-message-adapter-boundary.md
[layout-old]: adrs/adr-0017-remove-route-extractors-and-app-data.md
[layout-view]: adrs/adr-0031-lend-connection-identity-and-state-to-handlers.md
[layout-frame]: rfcs/rfc-0006-configurable-framing-primitives.md
[layout-budget]: rfcs/rfc-0007-budgets-scheduling-and-assembly.md
[layout-test]: rfcs/rfc-0008-external-adapter-conformance-harness.md

### 4.5. Routing and dispatch mechanism

The adapter selects an operation using the native header and connection state.
An operation may have a different reply type, several replies or none. Preserve
the peer's correlation rules through asynchronous completion.

## 5. Application interfaces

[ADR 017][layout-old] removed the unwired extractor and application data
interfaces. See [the users' guide](users-guide.md) for current registration and
[ADR 031][layout-view] for connection state. Section 4.4 describes the proposed
typed interface.

### 5.4. Middleware and extensibility

> **Status: original design intent.** This section records why the middleware
> system exists and how it is shaped. The current reference is the users'
> guide's [Writing a `Transform`](users-guide.md#writing-a-transform) and [What
> `from_fn` is for](users-guide.md#what-from_fn-is-for) sections; the text and
> diagram below have been corrected to match the implemented API.

"wireframe" incorporates a middleware system conceptually similar to Actix
Web's 5, allowing developers to inject custom logic into the message processing
pipeline.

- `WireframeMiddleware` **Concept**: Middleware in "wireframe" is defined by
  implementing a pair of traits, analogous to Actix Web's `Transform` and
  `Service` traits.

- The `Transform` trait acts as a factory for the middleware service. Its
  `transform` method takes the inner service and returns the wrapper, and is
  annotated with `#[must_use = "use the returned middleware service"]` so a
  caller cannot silently discard it.

- The `Service` trait defines the actual request/response processing logic. A
  `ServiceRequest` carries the frame's payload bytes and an optional
  correlation identifier; it does not carry deserialized messages or connection
  setup state. Middleware may inspect or rewrite both. On a response route,
  middleware must preserve the `ServiceResponse` it received rather than
  replace it when the handler's deferred reply is still needed: clones share
  the take-once body slot, and changing `frame_mut()` does not change the
  deferred reply.

The relationships among these components are illustrated in the following
diagram:

For screen readers: The following class diagram shows the `Service`,
`Transform`, and `Middleware` traits; the `FromFn` transform and the
`FnService` and `HandlerService` implementations of `Service`; the `Next`
continuation that borrows a service; and `WireframeApp::wrap`, which accepts any
`Middleware`.

```mermaid
classDiagram
    class Service {
        <<trait>>
        +call(request: ServiceRequest) ServiceResponse
    }
    class Transform {
        <<trait>>
        +transform(service) Output
    }
    class Middleware {
        <<trait>>
    }
    class FromFn {
        +transform(service) FnService
    }
    class FnService {
        +call(request: ServiceRequest) ServiceResponse
    }
    class HandlerService {
        +from_service(id, service) HandlerService
        +call(request: ServiceRequest) ServiceResponse
    }
    class Next {
        +call(request: ServiceRequest) ServiceResponse
    }
    class WireframeApp {
        +wrap(middleware: Middleware) WireframeApp
    }
    Service <|.. FnService
    Service <|.. HandlerService
    Transform ..> Service : Output
    Transform <|.. FromFn : Output = FnService
    Middleware ..> Transform : requires HandlerService output
    WireframeApp ..> Middleware : requires
    Next ..> Service : borrows
    note for Middleware "Marker for Transform from HandlerService to HandlerService"
```

*Figure 1: Middleware traits, service implementations, and the `wrap` bound.
Signatures are simplified: `Service::call` returns
`Result<ServiceResponse, Self::Error>` and `WireframeApp::wrap` returns
`Result<Self>`.*

`middleware::from_fn` turns an async function or closure into a `Transform`.
`FromFn` implements `Transform<S>` for compatible service and callback types,
with `Output = FnService<S, F>`, which makes it useful for composing services
of your own and for testing. The `FnService` it produces is not a
`HandlerService`, however, and `WireframeApp::wrap` accepts only a
`Middleware`: the marker for
`Transform<HandlerService<E>, Output = HandlerService<E>>`. A `from_fn`-derived
transform therefore **cannot be passed to `wrap`**; the users' guide explains
this under [What `from_fn` is for](users-guide.md#what-from_fn-is-for).

Routed middleware implements `Transform<HandlerService<E>>` with
`Output = HandlerService<E>`. Its `transform` method wraps the inner service in
a `Service` implementation of its own, recovers the route identifier with
`HandlerService::id()`, and re-erases the wrapper with
`HandlerService::from_service(id, wrapper)`. The users' guide's
[Writing a `Transform`](users-guide.md#writing-a-transform) section works
through a complete `Tally` example, and
[`examples/ping_pong.rs`](../examples/ping_pong.rs) provides a runnable
`PongMiddleware` and `Logging` pair.

- **Registration**: Middleware is registered with the `WireframeApp` builder.
  Each `wrap` call adds one layer, and the first layer registered is outermost.
  This usage sketch stays `rust,ignore` because `PING`, `handler`, `Auth` and
  `Logging` are supplied by the surrounding application:

  ```rust,ignore
  let app = WireframeApp::new()?
      .route(PING, handler)?
      .wrap(Auth)?     // request first, response last
      .wrap(Logging)?; // request second, response first
  ```

  For `.wrap(A)?.wrap(B)?`, a request passes through A, then B, then the
  handler, and the response returns through B, then A. This assumes normal
  delegation; a layer may return early without calling the inner service.

- **Scope**: `wrap` applies to buffered `route`, `route_response`, and
  `route_fallible_response` routes. Streaming routes registered with
  `streaming_route` bypass the chain because they own the request body
  incrementally, and a fallback handler also runs outside it.

- **Use Cases**:

  - **Logging**: Recording details of incoming and outgoing messages.
  - **Authentication/Authorization**: Validating credentials present in messages
    or authorizing operations based on message content.
  - **Metrics**: Collecting data such as message counts per type and processing
    times for handlers.
  - **Frame/Message Transformation**: On-the-fly modification of frames or
    messages, such as encryption/decryption or compression/decompression.
    (Though complex transformations might be better suited to the codec layer).
  - **Request/Response Manipulation**: Modifying message content before it
    reaches a handler or before a response is sent.

The middleware system promotes a clean separation of concerns. Cross-cutting
functionalities like logging, authentication, or metrics collection can be
implemented as modular, reusable middleware components. This prevents the core
handler logic from being cluttered with these auxiliary tasks, leading to more
maintainable and focused handlers. This modularity is a key factor in reducing
overall application complexity, particularly in larger systems, mirroring the
advantages provided by Actix Web's middleware architecture.26 For instance, a
middleware could transparently translate between protocol versions, abstracting
that adaptation away from individual message handlers.
