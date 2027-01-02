# Changelog

All notable changes to this project will be documented in this file.

## Unreleased

- Add a native protocol adapter boundary under `wireframe::adapter`. A
  `NativeApp` pairs a `NativeFraming` value, a `NativeAdapter` and a
  `NativeHandler` with optional connection setup and teardown, and is hosted by
  `WireframeServer` through the same connection lifecycle as `WireframeApp`.
  The adapter maps complete native frames to dispatch, control, close or
  no-output actions, keeps protocol reply context in a non-cloneable
  `Operation`, and during normal processing settles each context exactly once
  by completion or typed abandonment. If an adapter call panics, the driver
  drops remaining contexts without either callback. `OperationTicket` is
  framework-local and has no integer conversion; inbound and outbound frames
  are independent types with no envelope, serializer or numeric route bound.
  The unpublished `crates/wireframe-toys` crate proves the boundary with
  runnable Modbus TCP (`modbus-tcp-toy`) and Hotline (`hotline-toy`) servers,
  hand-authored fixture exchanges, identifier property tests and a shared-API
  test. See [ADR 034](docs/adrs/adr-0034-native-protocol-adapter-boundary.md).
- **Breaking:** Collapse `WireframeServer` to three type parameters,
  `WireframeServer<F, T = (), S = Unbound>`. The server no longer carries the
  application's serializer, connection state, packet and codec types; an
  application is prepared once behind the sealed `ServerApplication` trait and
  served through the erased `ConnectionService`, so the accept loop, spawner and
  `wireframe_testing` harness are protocol-neutral. `AppFactory` and
  `FactoryResult` gain an associated `App` type. Closures returning a
  `WireframeApp` still infer unchanged. See the
  [migration guide](docs/v0-4-0-migration-guide.md#wireframeserver-takes-three-type-parameters).

## v0.4.0-alpha2

Upgrade both crates together. Start with the
[migration guide](docs/v0-4-0-migration-guide.md) for handler signatures, new
error variants and assembly limits.

- Share packet payload storage internally. This change does not guarantee
  zero-copy decoding. Native dispatch and hierarchical resource reservations
  remain design work.
- Restore the uncontended pool acquisition fast path. Check shared push rate
  limits, reject preamble buffer arithmetic overflow and keep dead-letter drop
  summaries from wrapping. Bound nested decoding in the packet example and
  escape peer-controlled log output in the chat and login examples.

- **Breaking:** Give handlers and middleware access to connection identity and
  state. Every `route`, `route_response`, and `streaming_route` handler now
  receives a `ConnectionView`, and routed middleware reads the same view from
  `ServiceRequest::connection`. The view carries the connection's
  `ConnectionId`, its peer address, `preamble::<P>()`, the preamble the server
  accepted, and `state::<T>()`, a shared borrow of the value
  `on_connection_setup` produced for that connection. Setup receives the view
  too, and the connection is published before it runs, so setup can find its
  own push handle in the `SessionRegistry`. Teardown still receives the setup
  value by value, exactly once. `Handler`, `ResponseHandler`, and
  `StreamingHandler` gain the view parameter and let the returned future borrow
  its arguments; `ServiceRequest` gains a lifetime; the `on_connection_setup`
  callback takes the view and its value must be `Sync`. A `from_fn` callback
  receives a detached request and reads the view from `Next::connection`; a
  callback that forwards with `Next::call` uses the new `from_fn_boxed`
  adapter, whose future may borrow the continuation. While a connection's setup
  runs, nothing drains its push queues, so an awaited or non-blocking push that
  finds one full returns `PushError::QueueFull` at once instead of waiting or
  reporting a drop as acceptance
  ([#1071](https://github.com/leynos/wireframe/issues/1071)). A push-queue
  template that cannot be built now fails the connection before setup runs. See
  [ADR 031](docs/adrs/adr-0031-lend-connection-identity-and-state-to-handlers.md)
  and the
  [migration guide](docs/v0-4-0-migration-guide.md#handlers-take-a-connection-view).
  ([#1014](https://github.com/leynos/wireframe/issues/1014))
- Give `WireframeClient` the fragmentation and message-assembly layers the
  server has. `enable_fragmentation`/`fragmentation` split an oversized request
  and reassemble a fragmented reply under the server's size, concurrency, byte,
  and timeout bounds, and `with_message_assembler` assembles protocol-defined
  multi-frame replies before the caller's type is deserialized. An abandoned
  partial is reported as `ClientError::AssemblyTimeout`; a fragmented request
  that fails after writing a frame returns `ClientError::PartialWrite` and must
  not be retried on the same connection. Add `send_streaming_with_header` for a
  header generated per chunk, so a protocol can encode a length, sequence
  number, or final-fragment flag without framing by hand. See the
  [users' guide](docs/users-guide.md#fragmentation) and
  [client design](docs/wireframe-client-design.md#fragmentation-and-message-assembly).
  ([#1030](https://github.com/leynos/wireframe/issues/1030))

- Carry the decoded preamble into the connection that follows it.
  `WireframeServer` no longer drops the preamble once the success callback has
  accepted it: the value moves into the connection and protocol hooks read it
  with the new `ConnectionContext::preamble::<P>()`, so a protocol whose
  opening exchange selects per-connection behaviour needs no global or
  task-local side channel. A preamble that fails to decode, is rejected by the
  success callback, belongs to a handshake abandoned by shutdown, or belongs to
  a connection handed to a raw phase by `on_preamble_decode_outcome` is dropped
  before the connection closes, and an accepted one is dropped with its
  connection, or with the last clone of its context if a hook kept one.
  Callback signatures are unchanged. Route handlers, middleware, and connection
  setup read the same value from `ConnectionView::preamble`. See
  [ADR 029](docs/adrs/adr-0029-carry-the-decoded-preamble-into-the-connection-context.md).
  ([#1015](https://github.com/leynos/wireframe/issues/1015))

- **Breaking:** Provide a public server-initiated connection close with
  flush-before-close. `PushHandle::close` and `SessionRegistry::close` end one
  connection from any task, by handle or by `ConnectionId`, and report a
  `CloseOutcome`; `request_close` records the same request without waiting.
  `CloseMode::Graceful { deadline }` stops reading and attempts to finish the
  reply in flight and write the frames already queued on the push lanes; when
  the deadline passes, those writes are abandoned and the connection closes at
  once. `CloseMode::Immediate` cancels the connection's work, including a
  handler that never returns. A handler ends its own connection by returning
  `Response::close_after`, which is a normal completion and is neither logged
  nor counted as an error. `ServerShutdown::stop_with_drain` stops accepting
  and closes every connection gracefully under one deadline, so the server
  attempts to write a frame queued before the stop, up to that deadline;
  `stop()` is unchanged. Closing a connection that has already ended is a
  reported no-op. The new `Response::CloseAfter` variant is a compile-time
  break for exhaustive downstream matches. See
  [ADR 028](docs/adrs/adr-0028-server-initiated-connection-close.md), the
  [users' guide](docs/users-guide.md#closing-a-connection), and the
  [migration guide](docs/v0-4-0-migration-guide.md#response-gained-a-variant).
  ([#1017](https://github.com/leynos/wireframe/issues/1017))

- **Breaking:** Rename the Hotline-named example codec, example target and
  `wireframe_testing` fixtures to fixed-header names. The codec never
  implemented the Hotline transaction header: its field order, field meaning
  and size words all differ, so the formats are not interoperable and Hotline
  bytes can be misinterpreted. The valid byte layout is unchanged. The decoder
  now rejects a payload length the header's `u32` frame-length field cannot
  represent with `payload too large` before the size-consistency check, which
  also keeps the length arithmetic overflow-free on 32-bit targets.
  `FixedHeaderFrameCodec`, `examples/fixed_header_codec.rs` and the
  `valid_fixed_header_wire` fixture family replace the old names. Only the old
  Rust codec and fixture identifiers remain as deprecated aliases until a later
  breaking release; `CodecUnderTest::Hotline` and the `hotline_codec` example
  target are removed. Criterion identifiers change from `hotline_*` to
  `fixed_header_*`, including embedded stage segments such as
  `middleware_passthrough_hotline_*`, so saved baselines need new measurements.
  See the
  [migration guide](docs/v0-4-0-migration-guide.md#hotline-named-codec-and-fixtures-are-now-fixed-header-names).
  ([#1026](https://github.com/leynos/wireframe/issues/1026))

- Document the exact scope of the bundled example codecs. The MySQL example
  implements only the classic packet header and does not reassemble
  continuation packets or track sequence numbers. The RESP example implements a
  restricted RESP2 subset, rejects RESP3 types and is not a conformant Redis
  codec. ([#1026](https://github.com/leynos/wireframe/issues/1026))
- Add supplied client transports and post-preamble raw hand-over.
  `WireframeClientBuilder::for_stream` selects a caller-supplied
  `AsyncRead + AsyncWrite + Unpin` transport, and `connect_with` runs the
  framed client over it. The builder's stream type defaults to `TcpStream`, so
  existing preamble callbacks, `connect`, and pooled clients are unchanged.
  `WireframeClient::into_transport` flushes accepted frames, runs teardown, and
  returns the stream with its unread bytes in wire order. The default client
  codec leaves every incomplete frame in the buffer for that hand-over; a
  custom codec whose decoder consumes part of a frame cannot return it.
  `WireframeServer::on_preamble_decode_outcome` returns a `PreambleOutcome`
  that either enters the framed application or hands the owned `TcpStream` and
  its unread bytes to an application-owned raw phase, which runs under the same
  connection accounting, shutdown cancellation, and drain supervision. The
  callback writes its handshake reply through a write-only view, so it cannot
  consume bytes that belong to the raw phase. The hand-over carries a separate
  one-shot teardown awaited after completion, failure, cancellation, or a
  caught panic, and `drained()` includes it. See
  [ADR 0027](docs/adrs/adr-0027-supplied-client-transports-and-post-preamble-handover.md)
  and the
  [users' guide](docs/users-guide.md#running-the-client-over-a-supplied-transport).
  ([#1031](https://github.com/leynos/wireframe/issues/1031))

- **Breaking:** Bound the client preamble exchange with a default deadline.
  `WireframeClientBuilder` now starts with `DEFAULT_PREAMBLE_TIMEOUT` (10
  seconds), matching the server, so a peer that accepts the connection and
  never answers fails with `ClientError::PreambleTimeout` instead of waiting
  indefinitely. `preamble_timeout` stores the value on the builder, so it
  applies in either order relative to `with_preamble`; it previously had no
  effect when called first. `disable_preamble_timeout` restores an unbounded
  wait, and the last of the two setters wins. The deadline covers the write and
  reply handler only; TCP connect and the failure handler run outside it. See
  the [users' guide](docs/users-guide.md#client-preamble-exchange) and the
  [migration guide](docs/v0-4-0-migration-guide.md#client-preambles-have-a-deadline-and-typed-rejections).
  ([#1033](https://github.com/leynos/wireframe/issues/1033))

- **Breaking:** Report a socket write or flush failure during the client
  preamble as `ClientError::PreambleWrite`. Encoding failures remain
  `ClientError::PreambleEncode`, and the public `write_preamble` keeps its
  `bincode::EncodeError` signature and indices. The new
  `WireframeClientBuilder::on_preamble_reply` and `PreambleExchangeError` let a
  reply handler return `PreambleExchangeError::rejected` with protocol-defined
  data, which surfaces as `ClientError::PreambleRejected` with the original
  error as its source. Legacy `on_preamble_success` handlers still map to
  `ClientError::PreambleRead`. A text or server-first greeting can use
  `with_preamble(())` with a reply handler until RFC 0005 lands. See the
  [users' guide](docs/users-guide.md#text-and-server-first-greetings) and the
  [migration guide](docs/v0-4-0-migration-guide.md#client-preambles-have-a-deadline-and-typed-rejections).
  ([#1033](https://github.com/leynos/wireframe/issues/1033))

- Configure message assembly independently of transport fragmentation.
  `WireframeApp::message_assembly` takes a `MessageAssemblyConfig` that sets
  the largest assembled message (`with_max_message_size`) and the expiry of an
  incomplete one (`with_expiry`) for an installed `MessageAssembler`, whether
  or not fragmentation is enabled. An unset field keeps the value derived from
  fragmentation, or, when fragmentation is off, from thirty seconds and sixteen
  times the codec's frame length after it is clamped to the 16 MiB maximum;
  existing applications are unaffected. The codec's `max_frame_length` now only
  needs to describe the largest wire frame, and raising the assembly cap does
  not grow the read buffer. Derived memory budgets grow to admit an explicit
  cap; explicit `MemoryBudgets` apply as written. An expiry set with
  `with_expiry` is clamped between 1 ms and 24 hours and cannot be disabled; an
  expiry inherited from fragmentation is used as written, as before. The
  connection wakes at the earliest live assembly deadline, so a stalled
  assembly is evicted at its expiry even when `read_timeout_ms` is longer; an
  in-flight reply-producing action — a buffered handler or a reply being
  written to a peer that is not reading — defers the sweep until it settles.
  Every expired assembly increments the new
  `wireframe_message_assemblies_expired_total` counter, labelled by `kind`
  (`buffered` or `streaming`). See
  [ADR 026](docs/adrs/adr-0026-configure-message-assembly-independently-of-fragmentation.md).
  ([#1019](https://github.com/leynos/wireframe/issues/1019))

- Add an additive multiplexed client session. `wireframe::client::multiplex`
  keeps several requests outstanding on one connection and routes replies by a
  protocol-supplied frame-header key through `FrameCorrelation`, without
  rewriting payloads or casting keys to `u64`. The pending table is bounded by
  `MultiplexConfig::max_pending`, rejects duplicate keys and overflow, retains
  abandoned keys until their reply or close, and settles every waiter on
  termination. `WireframeClient` and the client pool are unchanged. See the
  [users' guide](docs/users-guide.md#native-correlation-and-multiplexed-sessions)
  and
  [client design](docs/wireframe-client-design.md#native-correlation-and-multiplexed-sessions).
  ([#1029](https://github.com/leynos/wireframe/issues/1029))

- Release the slot's protocol permit when a checked-out pooled operation is
  cancelled. The retained lease and every other lease on the same slot can make
  progress again, and the replacement socket reruns the preamble. A cancelled
  blocked checkout keeps its reservation while a split-phase reply is still
  pending. ([#827](https://github.com/leynos/wireframe/issues/827))

- Cover the retained-lease cancellation reproductions recorded in the follow-up
  issue. The same-lease regression is now a table over the follow-up operation,
  a whole `call` or a split-phase `send`, and it runs at the reported
  single-flight `max_in_flight_per_socket(1)` configuration. Each row also
  asserts the cancelled socket was discarded and replaced.
  ([#943](https://github.com/leynos/wireframe/issues/943))

- **Breaking:** Allow a non-unit `ProtocolError` with
  `WireframeApp::with_protocol`. The builder no longer requires
  `ProtocolError = ()`: a handler registered with the new
  `WireframeApp::route_fallible_response` may raise a typed error from a
  streamed reply as `WireframeError::Protocol`, and the installed protocol's
  `handle_error` hook receives the value. `ResponseHandler<E>` becomes
  `ResponseHandler<E, PE = ()>`; `route_response` keeps its signature and its
  `()` error, so existing registrations compile unchanged. The application
  carries the error as the new `wireframe::hooks::ErasedProtocolError`, which
  `protocol()` and `protocol_hooks()` on `WireframeApp` and `PreparedApp` now
  name in their return types instead of `()`. A handler that raises a type the
  protocol does not declare is logged as a warning and skips the hook. The
  connection actor's protocol error warning no longer formats the error value,
  which may now be a typed value carrying application data. See
  [ADR 023](docs/adrs/adr-0023-erase-the-protocol-error-at-the-application-builder.md)
  and the
  [migration guide](docs/v0-4-0-migration-guide.md#protocol-errors-may-be-typed).
  ([#1024](https://github.com/leynos/wireframe/issues/1024))

- Let `WireframeClient` frame with any `FrameCodec`, as the server does.
  `WireframeClientBuilder::with_codec` installs the codec that
  `WireframeApp::with_codec` takes, so a protocol with its own framing builds
  both ends from one definition. `WireframeClient`, `WireframeClientBuilder`,
  and `ResponseStream` gain a trailing codec type parameter that defaults to
  `ClientCodecConfig`, which now implements `FrameCodec`; the default builder's
  type, defaults, and wire format are unchanged. `send_streaming` takes its
  chunk limit from the codec's new provided method
  `FrameCodec::max_payload_length`, which defaults to `max_frame_length` and is
  overridden by a codec whose encoder accepts less, because it counts its own
  bytes against the frame or its length field cannot declare that limit.
  `WireframeClient::codec` returns the installed codec. The new provided method
  `FrameCodec::into_payload_buffer` hands a received payload to the client's
  after-receive hooks; its default copies, so existing codecs need no change.
  The pooled client keeps the default codec. See
  [ADR 022](docs/adrs/adr-0022-client-frames-with-the-servers-codec-contract.md)
  and the [users' guide](docs/users-guide.md#framing-with-the-servers-codec).
  ([#1027](https://github.com/leynos/wireframe/issues/1027))

- Add a per-connection inactivity deadline. `WireframeApp::inactivity` arms a
  deadline on every connection that expires after a configured period without
  activity. `ActivityRule` selects what re-arms it — by default a completed
  logical message, so the bytes of an unfinished frame or message never
  postpone the expiry — and `InactivityHandle`, reached through
  `ConnectionContext::inactivity`, re-arms or disarms it from any task. The
  expiry is delivered on the connection's own task to the new
  `WireframeProtocol::on_inactivity_expired` hook, which may queue frames and
  returns `InactivityDecision::Close` (the default), `Rearm`, or `Disarm`. A
  close for inactivity is a normal completion, so teardown runs once.
  `CustomProtocolHooks` gains a matching `on_inactivity_expired` field, and
  each expiry increments `wireframe_inactivity_expiries_total`.
  `read_timeout_ms` keeps its meaning. See
  [ADR 032](docs/adrs/adr-0032-per-connection-inactivity-deadline.md) and the
  [users' guide](docs/users-guide.md#closing-idle-connections).
  ([#1021](https://github.com/leynos/wireframe/issues/1021))

- Adopt `bytebudget` for retained payload byte accounting. Fragment
  reassembly and message assembly now reserve and release payload bytes through
  one crate-private adapter over `bytebudget` `0.0.1-rc.1`, which is a new
  mandatory dependency. Charges remain logical payload lengths;
  `max_buffered_bytes` and the message-assembly aggregate budgets keep their
  existing meanings. Message-assembly aggregate arithmetic is now checked: a
  charged total that `usize` cannot represent is rejected as an overflow
  instead of saturating, and an uncapped state reports
  `ConnectionBudgetExceeded` with `attempted: usize::MAX` and
  `limit: NonZeroUsize::MAX`. This is a behaviour change for totals that exceed
  `usize`; error variants and the `usize` accessors are unchanged, so there is
  no source-breaking API change.
  ([#988](https://github.com/leynos/wireframe/issues/988))

- Add opt-in routed client operations for server-initiated frames.
  `WireframeClient::call_correlated_routed` and `call_streaming_routed` take a
  caller-owned `UnsolicitedRouter` and classify every decoded frame before
  correlation validation. `InboundClass::Reply` frames follow the existing
  reply rules; `Unsolicited` frames are delivered through a bounded `try_send`
  sink; `Ignore` frames are consumed. The bundled `CorrelationClassifier`
  treats terminators and frames carrying the in-flight identifier as replies,
  while a protocol whose identifiers can coincide supplies its own classifier.
  Delivery is fail-fast: a full or closed sink retains the rejected packet,
  returns `ClientError::UnsolicitedSink`, and marks the connection unsafe for
  pooled reuse. `UnsolicitedRouter::take_rejected` recovers the packet, and a
  retained packet blocks the next routed operation with
  `UnsolicitedSinkError::RejectedPending`. `RoutedResponseStream` ends cleanly
  on a reply terminator carrying the in-flight identifier or no identifier,
  yields `StreamCorrelationMismatch` for a different identifier, and bounds the
  frames consumed per poll. A terminal routed-stream error notifies the client
  error hook before the error is yielded. Routed operations report fixed-label
  outcome and sink-failure metrics and log sink refusals. The existing `call`,
  `call_correlated`, `call_streaming`, and `receive_streaming` keep their
  behaviour. See
  [receiving server pushes on the client](docs/users-guide.md#receiving-server-pushes-on-the-client).
  ([#1028](https://github.com/leynos/wireframe/issues/1028))

- Remove the quadratic expiry scan from the inbound fragment reassembler.
  `Reassembler::push_at` now walks a start-time index holding one
  `(started_at, message id)` record per buffered partial, so an unexpired push
  inspects one deadline and a sweep costs only the expired prefix plus one
  check. Previously every fragment re-scanned the whole partial map, costing
  O(n) per fragment and O(n²) for a run of fragments with distinct identities
  (CWE-407). The inclusive timeout boundary, first-fragment anchoring,
  caller-driven purge, and the identifiers reported by `purge_expired` are
  unchanged; the order in which evicted identifiers are reported is unspecified.
  ([#829](https://github.com/leynos/wireframe/issues/829))

- **Breaking:** Add `Response::WithFollowUps` and the
  `Response::with_follow_ups` builder. A handler can now write a correlated
  reply followed by frames that keep their own correlation identifiers,
  including none, as protocols such as Hotline require. The follow-ups are
  written after the reply and its stream terminator, and before
  `on_command_end`; a failed or cancelled reply skips them, and middleware that
  returns a fresh `ServiceResponse` discards them. Ordinary push-queue order
  relative to a handler's reply remains unspecified. `Response` gained a
  variant, so exhaustive downstream matches need a new arm. See the
  [users' guide](docs/users-guide.md#replies-and-their-follow-ups) and the
  [migration guide](docs/v0-4-0-migration-guide.md#response-gained-a-follow-up-variant).
  ([#1022](https://github.com/leynos/wireframe/issues/1022))

- Reject a stream terminator whose correlation identifier names another
  request. `ResponseStream` used to accept any terminator, so a frame intended
  for a different request could end the current stream successfully, and the
  caller could not tell truncation from normal completion. A terminator with no
  correlation identifier still ends the stream cleanly; one that carries a
  different identifier now yields `ClientError::StreamCorrelationMismatch`.
  Protocols that stamp a fixed identifier must omit it instead: a prepared
  server connection cannot derive the request's own. See the
  [migration guide](docs/v0-4-0-migration-guide.md#terminators-must-omit-or-match-the-correlation).
  ([#833](https://github.com/leynos/wireframe/issues/833))

- **Breaking:** Bound concurrent message assemblies and charge their fixed
  overhead. `MessageAssemblyState` caps in-flight assemblies at 64 by default
  on the server path, configurable with
  `WireframeApp::max_concurrent_assemblies`, and charges
  `MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES` (64) per entry against the aggregate
  connection and in-flight budgets, so an empty first frame no longer counts as
  zero bytes. Admission, completion, and memory-pressure checks read running
  totals instead of rescanning every assembly, and expiry walks a start-time
  index rather than the whole map. `total_buffered_bytes` still reports exact
  payload bytes; `total_charged_bytes` reports the budget figure. A first frame
  beyond the cap fails with the new
  `MessageAssemblyError::TooManyConcurrentAssemblies`, which is a compile-time
  break for exhaustive downstream matches. `purge_expired` and
  `purge_expired_at` now return `PurgedAssemblies`, reporting buffered keys and
  streaming identities from the same call. Directly constructed state remains
  uncapped unless `with_max_concurrent_assemblies` is called. See
  [ADR 021](docs/adrs/adr-0021-bound-concurrent-message-assemblies.md) and the
  [migration guide](docs/v0-4-0-migration-guide.md#message-assembly-caps-and-charges-partials).
  ([#830](https://github.com/leynos/wireframe/issues/830))

- Answer messages whose identifier has no registered route with an optional
  `WireframeApp::fallback` response handler. The handler keeps the original
  identifier, correlation identifier, and payload, may return any `Response`
  variant including `Response::Empty`, and does not run `wrap` middleware.
  Without a fallback, unmatched identifiers are logged and dropped as before.
  The fallback never receives a streaming body; only an identifier registered
  with `streaming_route` opens one. See
  [ADR 024](docs/adrs/adr-0024-unknown-route-fallback-handler.md) and the
  [users' guide](docs/users-guide.md#fallback-handlers).
  ([#1016](https://github.com/leynos/wireframe/issues/1016))

- **Fixed:** Reject unrepresentable aggregate assembly totals instead of
  saturating them into the configured limit. The charged total and the incoming
  first-frame charge now use checked multiplication and addition, so a sum
  beyond `usize::MAX` fails with the existing connection or in-flight budget
  error and `attempted: usize::MAX`. Equality with a limit is still admitted,
  the connection budget is still reported before the in-flight budget, and a
  state with no aggregate budget now fails closed when its charged total cannot
  be represented. A refused first frame adds no partial and no charge to the
  ledger. See
  [ADR 021](docs/adrs/adr-0021-bound-concurrent-message-assemblies.md).

  Related issues:

  - [#991](https://github.com/leynos/wireframe/issues/991)
  - [#987](https://github.com/leynos/wireframe/issues/987)
  - [#825](https://github.com/leynos/wireframe/issues/825)

## v0.4.0-alpha1

- Deliver streaming request bodies to route handlers. A route registered with
  `WireframeApp::streaming_route` receives `RequestParts` and a
  `RequestBodyStream` while the message's frames are still arriving, under the
  same per-message cap, declared-total check, and connection byte budgets as
  buffered assembly. The handler returns an `Option<Bytes>` reply, and
  middleware does not run for these routes. A connection streams one body at a
  time: a message that completes while another body owns the slot is parked and
  delivered afterwards as a pre-filled body. See
  [ADR 018](docs/adrs/adr-0018-streaming-request-body-dispatch.md) and the
  [users' guide](docs/users-guide.md#streaming-request-body-consumption).
  ([#876](https://github.com/leynos/wireframe/issues/876))

- Release the server listener when the last accept loop exits. New connections
  can be refused while in-flight tasks are still draining after a shutdown
  request. A successful `ServerShutdown::drained()` confirms that those tasks
  have finished. ([#974](https://github.com/leynos/wireframe/issues/974))

- Publish the runtime-ownership decisions as accepted architecture records.
  [ADR 011](docs/adrs/adr-0011-runtime-ownership-and-task-lifetime-boundaries.md)
  fixes the task-lifetime and shared-root rules,
  [ADR 012](docs/adrs/adr-0012-prepared-application-templates-and-connection-local-runtimes.md)
  fixes one prepared application per server run with one connection-local
  runtime per connection, and
  [ADR 013](docs/adrs/adr-0013-single-owner-client-pool-scheduler-and-slot-graph.md)
  fixes the persistent single-owner client-pool scheduler and index-based slot
  graph. ADRs 011 and 012 record the completed #644, #648, and #879
  refinements, and the
  [developers' guide](docs/developers-guide.md#ownership-and-async-lifetime-checklist)
  carries the review checklist derived from them. The
  [runtime-ownership baselines](docs/runtime-ownership-baselines.md) record the
  factory, middleware-transform, scheduler-spawn, and allocation evidence.
  ([#649](https://github.com/leynos/wireframe/issues/649))

- Add `wireframe_testing::server_harness`, a protocol-agnostic lifecycle
  harness. It accepts a fully configured but unbound `WireframeServer` of any
  serializer, codec, preamble, and worker count, binds a reserved loopback
  listener, waits for readiness, and returns a non-generic
  `RunningWireframeServer` with its bound address and an idempotent
  `shutdown().await`. `ServerHarnessOptions` bounds readiness and the drain, and
  `ShutdownOutcome` reports `Completed`, `AbnormalTermination`, or `TimedOut`.
  The helper reserves the server's `ready_signal`, and dropping the handle is a
  synchronous shutdown request rather than a wait. `spawn_wireframe_pair` and
  `spawn_wireframe_pair_default` now delegate to the harness with unbounded
  waits; their reachable failure variants and message shapes are unchanged.

- Publish the workspace from a version tag, through crates.io Trusted
  Publishing and lading, with archive digest checks before upload and
  verification against the bytes served by crates.io. See
  [ADR 019](docs/adrs/adr-0019-publish-the-workspace-through-trusted-publishing.md).

- Import the registry-observation and byte-verification scripts from
  `leynos/netsuke`, with their tests, under `scripts/release`.

- Package and rehearse workspace releases with lading through
  `make package-crates` and `make publish-check`. See
  [Releasing the Wireframe crates](docs/releasing-crates.md).

- Consult `RecoveryPolicyHook` on decoder failures from live server
  connections and, with the default `metrics` feature, emit
  `wireframe_codec_errors_total` once per failure, labelled with the error type
  and the applied policy. With no hook installed the applied policy remains
  disconnect, and a failure buffered when reading stops for a reason other than
  that failure — a response that ended the connection, a server shutdown, or
  memory pressure — is reported as that disconnect without consulting the hook.
  An end-of-stream (`decode_eof`) failure read while a response or a queued
  push write is still pending also ends the connection, rather than waiting for
  a frame that can never arrive, so the protocol's `on_eof` hook still observes
  a peer that truncates mid-frame. The built-in length-delimited codec now
  classifies an oversized frame as `error_type="framing"` instead of `"io"`.
  ([#878](https://github.com/leynos/wireframe/issues/878))

- **Breaking:** Collapse the avoidable inner sharing beneath `PreparedApp`.
  `Arc<PreparedApp>` is the one shared root for every connection, so the
  prepared application now boxes its serializer, lifecycle callbacks, and
  message assembler, and route handlers move into the prepared services without
  an extra clone. Connections borrow these values, which means the connection
  path no longer requires `S: Clone`. The message assembler gets its own
  reference-counting layer only if a caller clones it out of the app, which the
  new borrowed accessor rules out: `WireframeApp::message_assembler` and
  `PreparedApp::message_assembler` now return `Option<&dyn MessageAssembler>`
  rather than the borrowed `Option<&Arc<dyn MessageAssembler>>` that callers
  had to clone. A caller that needs an assembler to outlive the application
  must keep its own handle — the trait has no `Clone` bound, and an `Arc` is
  not installed as one — so wrap the shared value in a forwarding newtype that
  implements `MessageAssembler` and install a separate value. The installed
  protocol keeps its `Arc`, because a connection holds exactly one strong
  reference to it. See the
  [v0.3-to-v0.4 migration guide](docs/v0-4-0-migration-guide.md#application-owned-values-beneath-preparedapp).
  ([#648](https://github.com/leynos/wireframe/issues/648), [#598](https://github.com/leynos/wireframe/issues/598))

- Complete `WireframeProtocol` hook dispatch on prepared server connections.
  `on_eof` now runs when a peer disconnects mid-header or mid-frame, receiving
  the structured `EofError` and every byte the framed reader still held for the
  abandoned frame, length prefix included; a clean close at a frame boundary, a
  malformed frame, and a transport error reach no hook. A decoder opts in by
  returning `CodecError::Eof` from `decode_eof`; the bundled
  `LengthDelimitedFrameCodec` already does. A frame a push policy discards is
  counted by the new `wireframe_push_drops_total` counter, labelled by policy
  and by whether a dead-letter queue was absent, full, or closed, so a loss its
  producer was told had succeeded stays observable. An end-to-end suite now
  proves each hook's firing and order through a real `WireframeServer`.
  ([#879](https://github.com/leynos/wireframe/issues/879))
- **Breaking:** Remove the `wireframe::extractor` module, `AppDataStore`, and
  `WireframeApp::app_data`. No dispatch path invoked the extractor traits, so
  handlers could never receive `SharedState<T>`, `Message<T>`,
  `ConnectionInfo`, or `StreamingBody`. Capture an `Arc` in the handler closure
  for shared state and decode envelopes directly; see
  [ADR 017](docs/adrs/adr-0017-remove-route-extractors-and-app-data.md) and the
  [migration guide](docs/v0-4-0-migration-guide.md#removed-extractors-and-app_data).
  ([#877](https://github.com/leynos/wireframe/issues/877))

- Give server connections a push path. `WireframeApp::with_push_queues` stores a
  `PushQueuesBuilder` template that each accepted connection clones, so every
  connection gets independent capacity, rate-limiter state, and dead-letter
  routing, and the template is validated during preparation.
  `WireframeProtocol::on_connection_setup` receives the connection's
  `PushHandle`, and `ConnectionContext` now carries the server-allocated
  `ConnectionId`. `WireframeApp::with_session_registry` shares a
  `SessionRegistry` that each connection joins before setup and leaves when its
  task ends; `SessionRegistry::allocate_and_publish` claims an identifier and
  publishes the handle in one atomic step, from `1`, never reusing one, and
  skipping an identifier a live entry occupies, and `SessionRegistry::insert`
  now returns whether it published the handle and refuses to replace a live
  entry. Deregistration removes an entry only while it still holds the ending
  connection's own handle. Pushed frames reach the client over the same
  transport as handler responses, subject to priority, fairness, rate limiting,
  and the dead-letter queue, and interleave on the wire with streamed
  responses. The strict correlation-validated methods accept only data frames
  stamped with the in-flight identifier (an identifier-less terminator still
  ends a stream cleanly), while `call` still returns the next frame regardless.
  The routed client operations deliver a non-terminator frame with a different
  or absent identifier to a caller-owned sink instead of ending the call; a
  reply terminator without an identifier ends the stream cleanly, and one with
  a different identifier yields `StreamCorrelationMismatch`. A clean peer close
  attempts to drain queued frames, but a write that fails or is abandoned drops
  the frames still behind it; on shutdown, a handler run that has not yet
  delivered a push batch keeps its lanes open until it does, after which queued
  frames are discarded and later pushes fail with `PushError::Closed`. A push
  whose encoded payload exceeds the connection codec's frame limit is refused
  with `PushError::FrameTooLarge` before it is queued, so a frame that is
  already unencodable cannot end the connection after its producer was told the
  push succeeded. That check runs when the frame is enqueued, before the
  protocol `before_send` hook; a hook that enlarges a frame past the codec's
  limit is instead rejected when the frame is written. A template's own
  `max_frame_len` and the codec's ceiling are both enforced, each with the
  payload measure it was configured with, so adding the codec limit never
  relaxes a template's bound. `PushError` gains `RateLimited`: `try_push` draws
  on the same rate limit as the awaited helpers and refuses rather than waiting
  when no permit is available. A preamble that encodes to no bytes, including
  the default `()`, decodes without reading, so a client that sends nothing
  still reaches connection setup and receives its first push. `PushHandle` and
  `PushQueuesBuilder` gain `Clone` implementations that do not require
  `F: Clone`. **Breaking:** `ConnectionContext` is `#[non_exhaustive]` and no
  longer a unit struct, and `WireframeApp::with_push_dlq` is deprecated since
  0.4.0 in favour of a `dlq` sender on the queue template.
  ([#875](https://github.com/leynos/wireframe/issues/875))

- Add `WireframeApp::route_response` and `ResponseHandler<E>` so a route can
  return a whole `Response`: a single frame, a vector, an empty reply, a
  stream, or a multi-packet channel. Each prepared server connection now owns a
  private connection actor, so streamed and multi-packet responses are driven
  to completion through the connection's `FramePipeline` before the next
  inbound frame is dispatched; the read half may buffer one subsequent request
  while the response runs, but that frame is not dispatched until the response
  finishes. Data frames carry the request correlation id when the request
  supplied one, and keep their own identifiers when it did not; a protocol
  terminator is written as the protocol encoded it. Fragmentation, outbound
  metrics, serialization, codec wrapping, and `before_send` therefore run in
  one fixed order for every handler response. The protocol's `on_command_end`,
  `handle_error`, and `stream_end_frame` callbacks now run on the prepared path;
  `on_command_end` therefore fires once for an ordinary `route` reply, which
  existing protocols previously did not observe. A completed stream is
  terminated by the codec frame `stream_end_frame` returns, written without
  decoding or re-wrapping so codec metadata outside the payload survives; the
  prepared path no longer decodes that frame into an `Envelope` or restamps its
  correlation identifier. The frame is not byte-preserved: `before_send` still
  runs, and a hook that rewrites frames rewrites the terminator too.
  `on_connection_setup` is invoked there with the connection's `PushHandle`, as
  described above. A peer that disconnects while a streamed response is idle no
  longer pins the connection: the read half is watched during the response, and
  the response is bounded when a buffered request stops that observation.
  **Breaking:** `PreparedApp::handle_connection_result` and the deprecated
  `WireframeApp::handle_connection*` methods now require `S: 'static` so the
  connection actor can retain the serializer in its protocol hooks. The
  active-connection gauge now covers the preamble handshake, application
  processing, and teardown.
  ([#874](https://github.com/leynos/wireframe/issues/874))

- **Breaking:** Protocol hooks are now one owner per connection rather than six
  cloned forwarding closures. `ProtocolHooks` is an enum of `None`, `Protocol`,
  and `Custom`; replace a `ProtocolHooks { .. }` struct literal with
  `CustomProtocolHooks { .. }.into()`. A protocol-backed connection holds
  exactly one strong reference to the installed protocol once setup has
  completed, and `on_connection_setup` runs at most once per hooks value, while
  every packet-oriented outbound path — handler responses, push queues,
  streamed responses, multi-packet channels, and stream-end terminators — runs
  `before_send` exactly once per emitted packet. See the
  [v0.3-to-v0.4 migration guide](docs/v0-4-0-migration-guide.md#protocol-hook-ownership-and-dispatch).
  ([#644](https://github.com/leynos/wireframe/issues/644))

- Make `wireframe_testing` compile against `tokio-util` 0.7.20, whose extra
  `Encoder` implementations made `.into()` conversions ambiguous. The lock file
  held 0.7.19, so a fresh install failed while CI passed. The lock file now
  selects 0.7.20, and the `metadata_routing` example and the tests build with
  it.

- Check the declared minimum Rust version on every pull request, every push to
  `main` and every week, with both the committed lock file and freshly resolved
  dependencies, as concordat RT-026 requires, and declare the same minimum on
  `wireframe_testing`.

- Set the workspace version to `0.4.0-alpha1`, and rename the older migration
  guides to `docs/v0-2-0-migration-guide.md` and
  `docs/v0-3-0-migration-guide.md`, matching the v0.4.0 guide.

- Audit the README, users' guide, and migration guide against the code for
  v0.4.0-alpha1, and rewrite them. Rename the migration guide to
  `docs/v0-4-0-migration-guide.md`, matching other df12 projects. Every Rust
  example in the three now compiles or runs, and a suite validates their other
  fences and relative links. The guide previously described a `PayloadBytes`
  serializer API that does not exist.

- Clarify in rustdoc that `read_timeout_ms` is a housekeeping interval and that
  pool sockets open on first use. Mark `WireframeApp::handle_connection*`
  deprecated since 0.4.0, the release that deprecates them.

- Run doctests in CI. `make test` selects `--all-targets`, which excludes them,
  so no documented example was being compiled. Repair the `wireframe_testing`
  doctests, stop excluding that crate from `make test-doc`, restore it as a
  mutation target, and re-export `drive_with_frame_with_capacity_mut` and
  `drive_with_frames_with_capacity_mut` from its crate root.
  ([#578](https://github.com/leynos/wireframe/issues/578))

- **Breaking:** `benchmark_counters::CopiedBytes` gains a `deserialized` field,
  and `benchmark_counters::record_deserialized` records the payload a decoded
  frame materializes. The zero-copy copied-byte gate therefore covers four
  seams rather than three, including the inbound copy that a later envelope
  migration removes. A `benchmark-counters` build that constructs `CopiedBytes`
  exhaustively must name the new field; see the
  [v0.3-to-v0.4 migration guide](docs/v0-4-0-migration-guide.md#copied-byte-counters).
  The same change adds a buffer-identity and allocation-invariant gate to
  `wireframe_testing`, and a feature-gate probe proving the recorders stay
  inert without the feature.

- **Breaking:** Protocol `before_send` hooks now run for `WireframeApp`
  handler responses, not only actor-driven push and multi-packet frames. The
  hook sees the serialized, codec-wrapped frame before codec encoding and must
  keep it within `FrameCodec::max_frame_length`; the direct `send_response*`
  helpers still bypass it. See the
  [v0.3-to-v0.4 migration guide](docs/v0-4-0-migration-guide.md#protocol-hooks-see-handler-responses).
  ([#547](https://github.com/leynos/wireframe/issues/547))

- **Breaking:** Add aggregate limits to `FragmentationConfig` and extend
  `Reassembler::new` with optional partial-count and buffered-byte caps. Update
  downstream struct literals and constructor calls as described in the
  [v0.3-to-v0.4 migration guide](docs/v0-4-0-migration-guide.md). Default
  fragmentation now closes connections exceeding either aggregate cap. Retained
  fragment bytes also count towards connection memory-budget pacing and
  hard-cap aborts, even when message assembly is disabled. (#543)

- Breaking: `WireframeServer` now bounds the connection preamble read with
  `DEFAULT_PREAMBLE_TIMEOUT` (10 seconds) by default, so an unauthenticated
  connection cannot wait indefinitely for its first byte. Call
  `preamble_timeout(Duration)` to choose another deadline, or
  `disable_preamble_timeout()` to restore unbounded waiting when a peer
  legitimately needs it. `Duration::ZERO` still clamps to 1 ms. Addresses
  [#546](https://github.com/leynos/wireframe/issues/546) (finding
  `csf_b9252731043bde37f2f34d2f`). See `docs/v0-4-0-migration-guide.md`.

- Breaking: `WireframeServer::new` now evaluates its `AppFactory` once per
  server run, prepares the result once, and shares that immutable application
  root across connections. Move per-connection state to `on_connection_setup`,
  or use `WireframeServer::from_app(app)` when the application is already
  built. See `docs/v0-4-0-migration-guide.md` for migration examples. (#642)

- Breaking: `MessageAssemblyState` now enforces
  `FirstFrameHeader::total_body_len` as an authoritative declaration. A first
  frame whose body exceeds its declared total is rejected with
  `DeclaredTotalTooSmall`; a continuation that would overshoot the declaration
  is rejected with `DeclaredTotalExceeded`; and a completed body whose length
  differs from the declaration is rejected with `DeclaredTotalMismatch`.
  Protocol implementations must supply exact totals or leave `total_body_len` as
  `None`. Downstream exhaustive matches on `MessageAssemblyError` need arms
  for the three new variants. See
  [ADR 015](docs/adrs/adr-0015-declared-total-body-length-is-authoritative.md).
  ([#544](https://github.com/leynos/wireframe/issues/544))

- **Breaking:** `MessageAssemblyState` now measures the per-message size cap on
  everything a message retains — the first frame's metadata plus the
  accumulated body — instead of the body alone. A metadata-bearing message that
  previously completed at or below the body-only reading of the cap and above
  the real one is now rejected with `MessageTooLarge`. `MessageTooLarge`'s
  `attempted` field reports that metadata-inclusive total, and a first frame
  whose metadata plus body cannot be represented in `usize` is rejected even
  when the configured limit is `usize::MAX`. Because the cap is checked before
  the declared-total overrun on a continuation, a frame that violates both is
  now reported as `MessageTooLarge` rather than `DeclaredTotalExceeded`. Close
  the gap by lowering metadata or body sizes, or by raising `bytes_per_message`
  / the fragmentation `max_message_size`; see
  [ADR 002](docs/adrs/adr-0002-streaming-requests-and-shared-message-assembly.md).
  ([#825](https://github.com/leynos/wireframe/issues/825))
- Added scheduler and slot poison-recovery coverage, and extracted
  `scheduler_tests.rs` to keep `scheduler.rs` below 400 lines. (#539)
- Added client-pool lifecycle and slot-rotation coverage that kills the
  surviving shutdown and rotation mutants: a closed pool refuses later handle
  acquisitions, round-robin acquisition dispatches work on every configured
  slot, and waiters queued at shutdown are drained rather than left blocked.
  The drain test synchronizes on the per-pool `PoolTaskChurnObserver`
  `capacity_waits` counter, so it waits for acquisitions to park rather than
  for elapsed time. (#593)
- Client pool slot ordering rotates over indices rather than cloning slot
  owners, with regression coverage for cursor advancement, empty pools, and
  `usize` overflow in non-power-of-two pools, a behavioural scenario proving
  rotation across two live slots, and bounded
  `wireframe_pool_acquisitions_total` telemetry.
  ([#536](https://github.com/leynos/wireframe/issues/536))
- **Client (breaking):** Remove `SocketOptions::linger` and
  `WireframeClientBuilder::linger`. Tokio-managed client sockets must not use
  duration-based `SO_LINGER`; call `WireframeClient::close().await` for
  graceful shutdown. (#624)
- Renamed internal module `src/app/connection.rs` to
  `src/app/inbound_handler.rs` and `src/server/connection.rs` to
  `src/server/connection_spawner.rs` to clarify directionality and eliminate
  naming ambiguity with the public `src/connection/` module. No public API
  changes.
- Breaking: Marked `ServerError` as `#[non_exhaustive]`. Downstream consumers
  must add a wildcard arm when matching it.
- **Breaking:** Mark `ClientError` as `#[non_exhaustive]` and add the typed
  `PoolSaturated` error for rejected pool acquisitions; downstream exhaustive
  matches need a wildcard arm.
  ([#550](https://github.com/leynos/wireframe/issues/550))
- Breaking: Renamed `BackoffConfig::normalised` to `BackoffConfig::normalized`
  to align the public API spelling with American English.
- Breaking: Renamed the cargo feature flag `test-helpers` to
  `test-support`. Enable `test-support` to access exported test helper APIs. See
  `docs/v0-2-0-migration-guide.md` for the required `Cargo.toml` dependency
  update.
- Exposed `MAX_PUSH_RATE` for configuring push queue rate limits.
- Refactored the application module into the `src/app/` directory
  (13 focused files) to keep module sizes under 400 lines; public API exports
  remain unchanged. (PR #282)
- Added a `Fragmenter` helper that slices oversized messages into sequential
  fragments, stamping each piece with a `FragmentHeader` for transparent
  transport-level reassembly.
- Breaking: Changed `FragmentError::IndexOverflow` and
  `FragmentationError::IndexOverflow` from unit variants to struct variants
  carrying a `last: FragmentIndex` field. This field records the final valid
  index observed before the counter would overflow `u32::MAX`.

  **Migration guide:**

  Pattern matches against the old unit variant must be updated to destructure
  or wildcard the new field:

  ```rust
  // Before (0.1.x): unit variant
  match err {
      FragmentError::IndexOverflow => { /* ... */ }
      // ...
  }

  // After (0.2+): struct variant with `last` field
  match err {
      FragmentError::IndexOverflow { last } => {
          eprintln!("overflow after fragment index {last}");
      }
      // ...
  }
  ```

  The same change applies to `FragmentationError::IndexOverflow`:

  ```rust
  // Before (0.1.x)
  Err(FragmentationError::IndexOverflow) => { /* ... */ }

  // After (0.2+)
  Err(FragmentationError::IndexOverflow { last }) => {
      log::warn!("cannot fragment: index overflow after {last}");
  }
  ```

  If the `last` value is not needed, use `{ .. }` to ignore it:

  ```rust
  match err {
      FragmentError::IndexOverflow { .. } => { /* handle overflow */ }
      // ...
  }
  ```
