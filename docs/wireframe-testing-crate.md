# `wireframe_testing`: testing helpers for Wireframe

`wireframe_testing` is the companion crate for exercising Wireframe
applications and codecs in unit, integration, and behavioural tests. It
provides in-memory drivers for `WireframeApp` instances, codec-aware framing
helpers, and a scoped observability harness for log and metrics assertions.

## Motivation

Wireframe now supports pluggable protocol codecs (ADR 004). The test harness
must encode and decode frames using the selected `FrameCodec`, preserving
protocol metadata and correlation identifiers. It must also allow malformed
wire bytes for negative codec tests. ADR 006 proposes a unified test
observability harness, so tests can assert on logs and metrics
deterministically without external exporters.

## Design goals

- Work with any `FrameCodec`, including codecs that carry metadata and
  correlation identifiers.
- Preserve frame metadata when driving handlers or asserting responses.
- Allow raw byte injection for malformed frame and recovery tests.
- Provide per-test log and metrics capture without leaking global state.
- Keep helpers fast by using in-memory duplex streams instead of sockets.

## Crate layout

Paths below are relative to the `wireframe_testing/` package.

- `src/lib.rs` re-exports the public API.
- `src/helpers/` provides in-memory drivers and codec-aware encode/decode
  helpers, with reusable frame fixtures in `src/helpers/codec_fixtures/`
  (`mod.rs` for the public API and `internal.rs` for wire construction).
- `src/integration_helpers.rs` exposes shared helpers for integration tests.
- `src/reassembly/` contains deterministic assertion helpers for fragment and
  message-assembly outcomes.
- `src/observability/` implements the observability harness from ADR 006,
  split into `mod.rs`, `labels.rs`, and `assertions.rs`.
- `src/logging.rs` retains the standalone `LoggerHandle` fixture.
- `src/multi_packet.rs` keeps the `collect_multi_packet` helper.
- `src/client_pair.rs` provides the in-process server/client pair harness for
  loopback integration tests (roadmap `17.3.2`).
- `src/server_harness/` provides the protocol-agnostic server lifecycle
  harness (roadmap `17.3.3`), split into `handle.rs`, `lifecycle.rs`,
  `options.rs`, and `outcome.rs` so no module owns more than one concern.

## Dependencies

<!-- tested-example: wireframe-testing-crate-001 -->
```toml
[dependencies]
tokio = { version = "1", features = ["macros", "rt", "io-util"] }
wireframe = { version = "0.1.0", path = ".." }
bincode = "2.0"
bytes = "1.0"
futures = "0.3"
tokio-util = { version = "0.7", features = ["codec"] }
log = "0.4"
logtest = "2"
metrics = "0.24.3"
metrics-util = "0.20.0"
rstest = "0.18.2"
```

## Codec-aware drivers

The helpers use an in-memory driver over a `tokio::io::duplex` stream. New
tests should prepare a builder before driving a connection: `prepare().await`
consumes the `WireframeApp`, applies each route's middleware transforms once,
and returns an immutable `PreparedApp`. The prepared value can then be borrowed
by `drive_prepared_with_frames` for multiple connections without rebuilding its
route services. Both prepared helpers preserve the prepared codec type, so
custom `FrameCodec` implementations can use this migration path as well.
`PrepareError` is the typed preparation error; the convenience helper
`prepare_and_drive_with_frames` maps it to the helper's `io::Result` surface.

The existing builder-oriented drivers remain compatibility paths for tests that
have not migrated. They call the deprecated `WireframeApp::handle_connection`
methods and therefore rebuild route chains for each driven connection. The
driver is responsible for framing inbound and outbound data using the selected
`FrameCodec` and for surfacing server panics as `io::Error` values prefixed with
`server task failed`.

`wireframe_testing` retains the `TestSerializer` trait alias to keep bounds
readable:

<!-- tested-example: wireframe-testing-crate-002 -->
```rust,no_run
use wireframe::app::Envelope;
use wireframe::frame::FrameMetadata;
use wireframe::serializer::Serializer;

pub trait TestSerializer:
    Serializer + FrameMetadata<Frame = Envelope> + Send + Sync + 'static
{
}
```

### Driver entry points

Length-delimited helpers match the current `wireframe_testing` API and accept
raw frame bytes. Use `drive_with_frames` for pre-framed input (including
malformed frames) and `drive_with_payloads` to wrap payloads with the default
length-delimited framing.

This proposed API sketch stays `rust,ignore` because the helper bodies and
`TestSerializer`/`FrameCodec` details are omitted from the outline.

<!-- tested-example: wireframe-testing-crate-003 -->
```rust,ignore
use std::io;
use wireframe::app::{Packet, PreparedApp, WireframeApp};
use wireframe::codec::FrameCodec;

pub async fn drive_with_frames<S, C, E>(
    app: WireframeApp<S, C, E>,
    frames: Vec<Vec<u8>>,
) -> io::Result<Vec<u8>>
where
    S: TestSerializer,
    C: Send + 'static,
    E: Packet;

pub async fn drive_with_payloads<S, C, E>(
    app: WireframeApp<S, C, E>,
    payloads: Vec<Vec<u8>>,
) -> io::Result<Vec<u8>>
where
    S: TestSerializer,
    C: Send + 'static,
    E: Packet;

pub async fn drive_with_frames_mut<S, C, E>(
    app: &mut WireframeApp<S, C, E>,
    frames: Vec<Vec<u8>>,
) -> io::Result<Vec<u8>>
where
    S: TestSerializer,
    C: Send + 'static,
    E: Packet;

pub async fn drive_with_payloads_mut<S, C, E>(
    app: &mut WireframeApp<S, C, E>,
    payloads: Vec<Vec<u8>>,
) -> io::Result<Vec<u8>>
where
    S: TestSerializer,
    C: Send + 'static,
    E: Packet;

pub async fn prepare_and_drive_with_frames<S, C, E, F>(
    app: WireframeApp<S, C, E, F>,
    frames: Vec<Vec<u8>>,
) -> io::Result<Vec<u8>>
where
    S: TestSerializer,
    C: Send + 'static,
    E: Packet,
    F: FrameCodec;

pub async fn drive_prepared_with_frames<S, C, E, F>(
    app: &PreparedApp<S, C, E, F>,
    frames: Vec<Vec<u8>>,
) -> io::Result<Vec<u8>>
where
    S: TestSerializer,
    C: Send + 'static,
    E: Packet,
    F: FrameCodec;
```

Codec-aware helpers should be added as non-breaking extensions, so tests can
pass `FrameCodec` values and inspect protocol-specific frame metadata. Prefer
distinct names (for example, `drive_with_codec_frames`) so existing tests that
use raw byte frames continue to compile unchanged.

Behavioural details:

- `drive_with_frames` writes the provided bytes verbatim, making it the
  preferred helper for malformed frame and recovery tests.
- `drive_with_payloads` length-prefixes payload bytes before delegating to
  `drive_with_frames`.
- `drive_with_bincode` encodes a message with bincode and then length-prefixes
  the output before driving the app.
- `prepare_and_drive_with_frames` prepares a builder and drives one connection.
- `drive_prepared_with_frames` borrows a `PreparedApp`, so tests can reuse the
  same prepared route services across connections.
- Mutable variants (`drive_with_frames_mut`, `drive_with_payloads_mut`,
  `drive_with_frame_with_capacity_mut`, and
  `drive_with_frames_with_capacity_mut`) accept `&mut WireframeApp` and remain
  available for compatibility coverage; they use the deprecated builder
  connection path. The capacity-aware variants are re-exported from the crate
  root alongside the other drivers.
- I/O failures, framing errors, and server task panics are all returned as
  `io::Error` values, so tests can assert on error handling.

### Five-argument compatibility drivers

Four published helpers take five parameters, which is one above the repository's
`too-many-arguments-threshold = 4`:

- `drive_with_fragments_with_capacity`
- `drive_with_partial_fragments`
- `drive_with_partial_frames_with_capacity`
- `MessageAssemblySnapshot::new`

All four are present in the published 0.3.0 archive, so none can change shape
without breaking a consumer. They are resolved in two different ways because
they are two different kinds of API:

- **Compatibility shims keep their signature.** The three drivers carry a
  scoped
  `#[expect(clippy::too_many_arguments, reason = "compatibility with the
  existing wireframe_testing helper API")]`,
  not a crate-wide allowance, so the lint finding is scoped to the shim. They
  are not themselves `#[deprecated]`: the deprecation sits on the legacy
  builder connection path they drive, which the expectation accepts. Each is
  the *delegating* form. The four-argument helpers (`drive_with_fragments`,
  `drive_with_partial_frames`) call the capacity variants and supply
  `DEFAULT_CAPACITY`, so the capacity variants are the primitives and the
  four-argument helpers are the convenience wrappers.
- **The live constructor is scheduled to change shape.**
  `MessageAssemblySnapshot::new` is live and has no four-argument replacement,
  so it keeps a reasoned expectation until a named observation struct can
  replace the parameter list. Its two trailing `usize` counts are a data clump:
  seven of the nine in-repo call sites pass `0, 0`, which is what makes the
  grouping concrete. The deprecation-free path is to introduce
  `MessageAssemblyObservation<'a>` (with `Default` for the two counts), accept
  it as one parameter, and retain the published five-argument signature as a
  deprecated delegating shim.

Neither arrangement weakens the threshold: a new five-argument API in this
crate still fails Clippy. What the expectations record is that these four
parameter lists are published surface fixed by compatibility, not accidental
width.

### Slow-I/O drivers

Roadmap item `8.5.2` extends the in-memory harness with explicit slow reader
and slow writer simulation. The public surface uses one pacing type plus one
driver config:

<!-- tested-example: wireframe-testing-crate-004 -->
```rust,no_run
# fn example() -> Result<(), Box<dyn std::error::Error>> {
use std::{num::NonZeroUsize, time::Duration};
use wireframe_testing::{SlowIoConfig, SlowIoPacing};

let writer = SlowIoPacing::new(
    NonZeroUsize::new(8).ok_or_else(|| std::io::Error::other("chunk size must be non-zero"))?,
    Duration::from_millis(5),
);
let reader = SlowIoPacing::new(
    NonZeroUsize::new(32).ok_or_else(|| std::io::Error::other("chunk size must be non-zero"))?,
    Duration::from_millis(5),
);
let config = SlowIoConfig::new()
    .with_writer_pacing(writer)
    .with_reader_pacing(reader)
    .with_capacity(64);
# let _ = config;
# Ok(())
# }
```

The pacing applies to the client side of the in-memory duplex stream:

- `writer_pacing` throttles bytes written into the app.
- `reader_pacing` throttles bytes drained from the app.
- `capacity` controls how quickly the duplex buffer saturates, which is useful
  when asserting back-pressure behaviour.

Accessibility caption: Sequence diagram showing a test spawning an async
runtime task that drives slow-I/O helpers, optionally pacing writes into the
app and reads back out of it through Tokio time delays before returning the
captured bytes for back-pressure assertions.

<!-- tested-example: wireframe-testing-crate-005 -->
```mermaid
sequenceDiagram
    actor Test as Test
    participant Runtime as TokioRuntime
    participant Helper as SlowIoHelpers
    participant App as WireframeApp
    participant Writer as SlowWriterPacer
    participant Reader as SlowReaderPacer
    participant Time as TokioTime

    Test->>Runtime: spawn async test
    Runtime->>Helper: drive_with_slow_payloads(app, payloads, config)

    alt writer_pacing configured
        Helper->>Writer: start_paced_writes(payloads, config.writer_pacing)
        Writer->>App: send_first_chunk()
        loop for each remaining chunk
            Writer->>Time: sleep(config.writer_pacing.delay)
            Time-->>Writer: wake
            Writer->>App: send_chunk()
        end
    else no writer pacing
        Helper->>App: send_all_payloads()
    end

    alt reader_pacing configured
        Helper->>Reader: start_paced_reads(config.reader_pacing)
        Reader->>App: read_first_chunk()
        App-->>Reader: first_chunk_bytes
        Reader-->>Helper: append_to_output(first_chunk_bytes)
        loop while app_has_more_output
            Reader->>Time: sleep(config.reader_pacing.delay)
            Time-->>Reader: wake
            Reader->>App: read_chunk()
            App-->>Reader: chunk_bytes
            Reader-->>Helper: append_to_output(chunk_bytes)
        end
    else no reader pacing
        Helper->>App: read_all_output()
        App-->>Helper: all_bytes
    end

    Helper-->>Runtime: Result<Vec<u8>>
    Runtime-->>Test: assert_backpressure_behaviour()
```

Public entry points:

- `drive_with_slow_frames` for pre-framed raw bytes.
- `drive_with_slow_payloads` for default length-delimited payloads.
- `drive_with_slow_codec_payloads` for codec-aware payload round trips.
- `drive_with_slow_codec_frames` for codec-aware frame assertions.

These helpers are intentionally additive rather than replacing the existing
drivers. Existing tests keep the simpler fast-path helpers, while
back-pressure-focused tests opt into explicit pacing.

### Reassembly assertion helpers

Roadmap item `8.5.3` adds a public `wireframe_testing::reassembly` module for
deterministic assertions over two related but independent domains:

- transport fragment reassembly driven by `wireframe::fragment::Reassembler`;
  and
- protocol message assembly driven by
  `wireframe::message_assembler::MessageAssemblyState`.

The API uses typed snapshots plus typed expectation enums rather than macros.
That design keeps the helpers usable from ordinary integration tests and from
`rstest-bdd` step definitions, both of which prefer `Result`-returning helper
functions over panic-only assertions.

<!-- tested-example: wireframe-testing-crate-006 -->
```rust,no_run
use wireframe::message_assembler::{FrameSequence, MessageKey};
use wireframe_testing::reassembly::{
    MessageAssemblyErrorExpectation,
    MessageAssemblySnapshot,
    assert_message_assembly_error,
};

# fn check(snapshot: MessageAssemblySnapshot<'_>) -> wireframe_testing::TestResult {
assert_message_assembly_error(
    snapshot,
    MessageAssemblyErrorExpectation::SequenceMismatch {
        expected: FrameSequence(2),
        found: FrameSequence(3),
    },
)?;
# Ok(())
# }
```

Message-assembly helpers cover incomplete, completed, errored, buffered, and
evicted outcomes. Fragment helpers cover absent, completed, errored, buffered,
and evicted outcomes. The snapshots are intentionally caller-built views over
current state, which keeps the helper module independent of any one test world
or fixture shape.

### Buffer capacity and limits

The duplex stream buffer defaults to `TEST_MAX_FRAME`, matching the shared
length-delimited framing guardrail. Use `run_app` or the `*_with_capacity`
helpers to override this value; they reject a `capacity` of zero or above the
maximum ceiling with `io::ErrorKind::InvalidInput`.

Codec-aware helpers should instead read `FrameCodec::max_frame_length()` to
align buffer sizing with protocol framing rules.

### Frame encoding and decoding helpers

The current helpers focus on the default length-delimited framing used by
Wireframe tests:

<!-- tested-example: wireframe-testing-crate-007 -->
```rust
use tokio_util::codec::LengthDelimitedCodec;
use wireframe_testing::{decode_frames, decode_frames_with_max, encode_frame};

let mut codec = LengthDelimitedCodec::new();
let bytes = encode_frame(&mut codec, vec![1, 2, 3]).expect("frame encodes");
let frames = decode_frames(&bytes).expect("frames decode");
assert_eq!(frames, vec![vec![1, 2, 3]]);

// A lower ceiling rejects the same frame.
assert!(decode_frames_with_max(&bytes, 2).is_err());
```

### Bincode convenience wrapper

Most tests still send a single request encoded with bincode. Keep a small
wrapper that performs `bincode::encode_to_vec` with
`bincode::config::standard()` and drives the app:

This proposed wrapper stays `rust,ignore` because it is a signature-only sketch
whose body and `TestSerializer` implementation are not shown.

<!-- tested-example: wireframe-testing-crate-008 -->
```rust,ignore
use std::io;
use wireframe::app::{Packet, WireframeApp};

pub async fn drive_with_bincode<M, S, C, E>(
    app: WireframeApp<S, C, E>,
    msg: M,
) -> io::Result<Vec<u8>>
where
    M: bincode::Encode,
    S: TestSerializer,
    C: Send + 'static,
    E: Packet;
```

This usage fragment stays `rust,ignore` because `app`, the async runtime and
the surrounding test setup are supplied by the calling test.

<!-- tested-example: wireframe-testing-crate-009 -->
```rust,ignore
use wireframe_testing::{decode_frames, drive_with_bincode};

#[derive(bincode::Encode)]
struct Ping(u8);

let bytes = drive_with_bincode(app, Ping(1)).await?;
let frames = decode_frames(&bytes);
assert!(!frames.is_empty(), "expected at least one response frame");
```

## Codec fixtures

Add reusable fixtures to avoid duplicated framing logic in tests:

- Default codec fixtures that yield `Bytes` frames, oversized payloads, and
  truncated prefixes for negative tests.
- Example codec fixtures that mirror `wireframe::codec::examples` (for example
  the custom fixed header and MySQL), including helpers for correlation
  identifiers. The fixed-header fixtures produce the custom layout, not a real
  protocol's wire bytes.
- Invalid frame builders (bad lengths, missing headers, truncated payloads) for
  codec error and recovery assertions.

Fixtures should return `F::Frame` where possible and provide explicit
`wire_bytes()` helpers for malformed cases.

## Test observability harness

Introduce `wireframe_testing::observability`, providing an
`ObservabilityHandle` that combines log capture with metrics recording.

Key behaviours:

- Acquisition installs log capture via `LoggerHandle` and a scoped metrics
  recorder using `metrics_util::debugging::DebuggingRecorder`.
- Access is serialized with a global lock, so concurrent tests do not
  interfere, but the harness will reduce parallelism for the affected suite.
- Observability-heavy suites should run in a single-threaded test runner (for
  example, pass `--test-threads=1` for the affected test binary), or share a
  single `ObservabilityHandle` via a per-suite fixture to amortize setup costs.
- When partial parallelism is needed, group observability assertions into a
  dedicated test binary that runs serially, and keep the remaining test suite
  in the default parallel runner.
- Metrics snapshots should consume the captured values (matching
  `DebuggingRecorder` semantics) so `clear()` can be implemented by draining a
  snapshot.
- The handle should restore the previous recorder on drop by swapping the
  active recorder back into a global delegating recorder. This keeps the global
  recorder stable while still providing per-test isolation.
- When the `metrics` feature is disabled, the handle should still capture logs
  and return empty metric snapshots.

Implemented public API:

This API outline stays `rust,ignore` because its struct fields and method
bodies are deliberately omitted from the design sketch.

<!-- tested-example: wireframe-testing-crate-010 -->
```rust,ignore
use log::Level;
use wireframe_testing::LoggerHandle;
use wireframe_testing::observability::Labels;

pub struct ObservabilityHandle { /* fields omitted */ }

impl ObservabilityHandle {
    pub fn new() -> Self;
    pub fn logs(&mut self) -> &mut LoggerHandle;
    pub fn recorder(&self) -> &metrics_util::debugging::DebuggingRecorder;
    pub fn snapshot(&mut self);
    pub fn clear(&mut self);
    pub fn counter(&self, name: &str, labels: impl Into<Labels>) -> u64;
    pub fn counter_without_labels(&self, name: &str) -> u64;
    pub fn codec_error_counter(
        &self, error_type: &str, recovery_policy: &str,
    ) -> u64;
    pub fn assert_counter(
        &self, name: &str, labels: impl Into<Labels>, expected: u64,
    ) -> Result<(), String>;
    pub fn assert_no_metric(&self, name: &str) -> Result<(), String>;
    pub fn assert_codec_error_counter(
        &self, error_type: &str, recovery_policy: &str, expected: u64,
    ) -> Result<(), String>;
    pub fn assert_log_contains(
        &mut self, substring: &str,
    ) -> Result<(), String>;
    pub fn assert_log_at_level(
        &mut self, level: Level, substring: &str,
    ) -> Result<(), String>;
}

pub fn obs_handle() -> ObservabilityHandle;
```

Tests using `ObservabilityHandle` should not run concurrently; the global lock
serializes access, so favour a shared fixture or a dedicated serial test binary
for observability assertions.

### `Default` implementations

Both `LoggerHandle` and `ObservabilityHandle` implement `Default`. The
`default()` method delegates to `new()` in each case, so the two forms are
equivalent:

<!-- tested-example: wireframe-testing-crate-011 -->
```rust,no_run
use wireframe_testing::{LoggerHandle, observability::ObservabilityHandle};

// These two lines are identical in effect:
let handle = LoggerHandle::default();
let handle = LoggerHandle::new();

let obs = ObservabilityHandle::default();
let obs = ObservabilityHandle::new();
```

`Default::default()` (or a derived `#[derive(Default)]` on a fixture struct)
fits cases where the handle is a field of a larger fixture world and the
standard initialization machinery should construct it automatically. `new()`
fits cases where an explicit construction point with a visible call site is
required, for example during recovery from a poisoned mutex in test teardown.

`LoggerHandle::new()` is poison-tolerant: if a prior test panicked while
holding the shared logger mutex, `new()` recovers the guard and drains any
stale log records before returning the handle, so the next test begins from a
clean state.

The codec-error regression coverage added for roadmap item 9.7.4 establishes a
recommended pattern for taxonomy assertions:

- keep executable regressions in the repository-root `tests/` directory,
  because `wireframe_testing` is a dev-dependency rather than a workspace
  member;
- use the default `LengthDelimitedFrameCodec` directly when the test must
  retain typed `EofError` information, because the generic helper surface
  intentionally normalizes decoder failures to `io::Error`; and
- use `ObservabilityHandle` to assert that the chosen
  `error_type`/`recovery_policy` label pair is what the regression records.

## In-process server/client pair harness

`wireframe_testing::client_pair` provides a reusable harness for starting a
bound `WireframeServer` and a connected `WireframeClient` inside one test
process. Both sides communicate over a real loopback TCP socket so
compatibility assertions exercise the full network path.

### Public API

- `spawn_wireframe_pair(app_factory, configure_client)` — reserves a loopback
  listener, spawns a single-worker server, waits for readiness, connects a
  client through the supplied builder closure, and returns a `WireframePair`.
- `spawn_wireframe_pair_default(app_factory)` — convenience wrapper that
  connects a client with default builder settings.
- `WireframePair::client_mut()` — returns a `TestResult` containing a mutable
  reference to the connected client for request/response operations. Returns an
  error if called after shutdown. Streaming responses borrow the client
  exclusively, preserving Rust's ownership rules at the call site.
- `WireframePair::local_addr()` — returns the loopback address the server is
  bound to.
- `WireframePair::shutdown().await` — signals the server to stop, drops the
  client, and joins the server task.

### Shared echo app factory

`wireframe_testing::echo_app_factory` provides a ready-made app factory for
pair-harness tests. It accepts an `Arc<AtomicUsize>` counter and returns a
fallible closure (`Fn() -> TestResult<CommonTestApp>`) that builds a
`CommonTestApp` with a single route (message id `1`) whose handler only records
invocations. A lower-level `echo_handler` is also exported for custom app
construction.

### Lifecycle

The pair delegates the server lifecycle to `server_harness`. It reserves the
TCP listener through `unused_listener()` before spawning the server,
eliminating address-race flakiness, waits for readiness, and then runs the
default client's connection through the same ready-handle operation the
caller-supplied connector uses. If the client connection fails after the server
has started, the pair stops the server and awaits its drain before returning
the client's own error; a cleanup failure cannot replace that error.
`WireframePair` owns no abortable server task: dropping it drops the running
handle, whose `ServerShutdown` control requests shutdown synchronously and
releases the listener once the accept loops exit. The one task the pair *does*
spawn — the startup that binds and reaches readiness — is aborted if the future
awaiting it is cancelled, and awaited on the success path before the pair is
returned.

`shutdown()` returns `TestResult` rather than panicking or discarding server
failures because a swallowed `ServerError` would let a broken server pass a
test silently. Converting it into `TestError` lets callers propagate the
failure with `?` and attributes it to the assertion that exercised it, rather
than to an unrelated later failure or a hang.

The explicit shutdown path closes the client first, then requests the
non-blocking stop and awaits the handle's unbounded drain, so the server's
`TestResult` is always observed. Dropping the pair is the interruption path: it
requests shutdown without waiting, because `Drop` cannot await, and the
listener is released once the accept loops exit even if a request is still in
flight.

### Usage

<!-- tested-example: wireframe-testing-crate-012 -->
```rust,test_harness
use wireframe::app::WireframeApp;
use wireframe_testing::client_pair::spawn_wireframe_pair;
use wireframe_testing::TestResult;

#[tokio::test]
async fn example() -> TestResult<()> {
    let mut pair = spawn_wireframe_pair(
        || -> WireframeApp { WireframeApp::default() },
        |builder| builder.max_frame_length(2048),
    )
    .await?;

    let addr = pair.local_addr();
    assert!(addr.port() > 0);
    pair.shutdown().await?;
    Ok(())
}
```

### Rationale

The harness uses real loopback TCP rather than `tokio::io::duplex` because the
purpose of `17.3.2` is client/server compatibility, not in-memory app driving.
It lives in `wireframe_testing` rather than `wireframe::testkit` to avoid
widening the optional production feature surface for a purely test-facing
capability.

## Protocol-agnostic server lifecycle harness

`wireframe_testing::server_harness` starts a fully configured but unbound
`WireframeServer` and returns a handle that owns its lifecycle. Unlike the pair
harness, it fixes no serializer, codec, preamble, or client type, so a
downstream crate that speaks its own protocol can use it.

### Harness public API

- `spawn_wireframe_server(server)` — reserves a loopback listener, binds the
  server, waits for readiness under the default five-second bound, and returns a
  `RunningWireframeServer`.
- `spawn_wireframe_server_on(server, listener)` — the same, on a listener the
  caller reserved, so the test knows the address before the server starts.
- `spawn_wireframe_server_with_options(server, listener, options)` — the shared
  form, taking an optional listener and a `ServerHarnessOptions` policy.
- `spawn_wireframe_server_and_connect(server, connector)` — starts the server,
  passes the ready address to the connector once, and returns the running
  handle with the connector's client; a failed connector drains the server
  under its configured shutdown timeout before its error is returned.
- `RunningWireframeServer::local_addr()` — the address captured before binding.
- `RunningWireframeServer::shutdown().await` — issues the non-blocking stop,
  then awaits the drain under the configured bound.
- `RunningWireframeServer::shutdown_outcome()` — the recorded
  `ShutdownOutcome`, or `None` before any call has concluded.
- `ServerHarnessOptions` — readiness and shutdown bounds; `None` means wait
  indefinitely.

### Harness lifecycle

The harness reserves the listener first, reads its address from the standard
listener, installs its own readiness sender, and only then binds the server.
Reading the address before binding is what makes the reported address real
rather than an `Option`: binding calls `set_nonblocking` and adopts the same
socket, so the address cannot change.

Startup uses `WireframeServer::spawn`, which reports factory and preparation
errors before a control exists, and the harness then awaits the readiness
signal. A failed readiness wait stops the server before returning, because a
live server never drains unasked; a cleanliness failure that also fails to
clean up is reported as one message naming both causes.

`RunningWireframeServer` owns exactly one `ServerShutdown` and never clones or
exposes it. It has no `Drop` implementation: dropping the handle drops its only
control, which requests shutdown synchronously through the control's own drop
guard, so it behaves identically inside and outside a Tokio runtime and needs
no detached cleanup task. With the server's listener released when the accept
loops exit, a drop releases the port even while a request is in flight.

`shutdown()` is four steps: stop, await the drain under the chosen bound,
classify the outcome, and merge it into the record. `Completed` and
`AbnormalTermination` are absorbing, so a later call returns an equivalent
result; `TimedOut` is replaced by whatever the next call observes. Nothing is
mutated before the await except the idempotent stop, so a cancelled `shutdown`
future leaves the handle exactly as a fresh call finds it.

### Harness timeout policy

`ServerHarnessOptions` defaults both bounds to five seconds. A readiness
timeout returns `TestError::Timeout`; a shutdown timeout records `TimedOut` and
also returns `TestError::Timeout`. A repeated call after a timeout re-checks
with a zero bound instead of blocking again, so reporting a stuck drain does
not add a second wait to a failing test.

The pair harness passes `None` for both, preserving its historical unbounded
waits and adding no failure mode for existing callers.

### Harness usage

<!-- tested-example: wireframe-testing-crate-029 -->
```rust,no_run
use wireframe::{app::WireframeApp, server::WireframeServer};
use wireframe_testing::{TestResult, spawn_wireframe_server};

async fn example() -> TestResult<()> {
    let server = WireframeServer::new(|| -> WireframeApp { WireframeApp::default() }).workers(1);
    let mut running = spawn_wireframe_server(server).await?;

    assert!(running.local_addr().ip().is_loopback());
    running.shutdown().await?;
    Ok(())
}
```

### Ready-server composition

`spawn_wireframe_server_and_connect(server, connector)` is the connector
counterpart of `spawn_wireframe_server`. It starts the configured server,
passes the ready address to `connector` once, and returns the running handle
with the connector's client:

<!-- tested-example: wireframe-testing-crate-030 -->
```rust,no_run
use wireframe::{app::WireframeApp, server::WireframeServer};
use wireframe_testing::{TestResult, spawn_wireframe_server_and_connect};

async fn example() -> TestResult<()> {
    let (mut running, peer) = spawn_wireframe_server_and_connect(
        WireframeServer::new(|| -> WireframeApp { WireframeApp::default() }),
        |addr| async move { Ok(tokio::net::TcpStream::connect(addr).await?) },
    )
    .await?;
    drop(peer);
    running.shutdown().await?;
    Ok(())
}
```

The connector is `FnOnce(SocketAddr) -> Future<Output = TestResult<C>>`, and
`C` carries no `'static`, `Send`, `Clone`, `Debug`, or teardown bound. The
ready-handle half of the operation is shared with the default-client pair,
which keeps its own client error even when the cleanup also fails. The generic
helper returns the connector's error unchanged after a clean drain, and a
contextual `TestError::Msg` naming both causes, connector first, when the drain
fails or exceeds the configured shutdown timeout (five seconds by default).
Cancelling the helper future while the connector is running drops the only
`RunningWireframeServer` control, which requests shutdown synchronously; the
listener is released when the accept loops exit, without waiting for the
connector or any in-flight request.

### Harness rationale

The pair harness cannot serve a downstream protocol: it builds the server for
you and fixes the client type. Hand-rolling the lifecycle instead is where port
races and hanging suites come from, so the lifecycle belongs in one tested
place. Wrapping `ServerShutdown` rather than spawning `run_with_shutdown` with a
`oneshot` and a `JoinHandle` reuses the server's own idempotent stop,
repeatable terminal observation, and runtime-free drop cancellation instead of
reimplementing them.

### Table 3: identifying the failing stage

With typed variants, the stage is identified by the operation and the variant
together, without parsing text.

<!-- markdownlint-disable MD013 -->

| Operation             | Variant                                         | Stage                           |
| --------------------- | ----------------------------------------------- | ------------------------------- |
| `spawn_*`             | `TestError::Io`                                 | listener reservation or address |
| `spawn_*`             | `TestError::Server(ServerError::Bind(_))`       | bind                            |
| `spawn_*`             | `TestError::Server(FactoryBuild or Prepare)`    | application startup             |
| `spawn_*`             | `TestError::Timeout(_)`                         | readiness                       |
| `spawn_*`             | `TestError::Msg(_)`                             | readiness, with cleanup failure |
| `shutdown`            | `TestError::Timeout(_)`                         | drain bound                     |
| `shutdown`            | `TestError::Server(AbnormalTermination { .. })` | server termination              |
| `spawn_*_and_connect` | connector's own variant                         | connect                         |
| `spawn_*_and_connect` | `TestError::Msg(_)`                             | connect, with cleanup failure   |

<!-- markdownlint-enable MD013 -->

## Helper macros

Keep `push_expect!` and `recv_expect!` for concise async assertions, with error
messages that include call-site information in debug builds.

## Example usage

<!-- tested-example: wireframe-testing-crate-013 -->
```rust,test_harness
use std::sync::Arc;

use wireframe::app::{Envelope, WireframeApp};
use wireframe_testing::{TestResult, decode_frames, drive_with_bincode, obs_handle};

#[tokio::test]
async fn round_trips_with_codec() -> TestResult<()> {
    let app: WireframeApp = WireframeApp::new()?
        .route(1, Arc::new(|_: &Envelope, _| Box::pin(async {})))?;
    let env = Envelope::new(1, Some(5), vec![1, 2, 3]);
    let out = drive_with_bincode(app, env).await?;
    let frames = decode_frames(&out)?;
    assert_eq!(frames.len(), 1);
    Ok(())
}

#[tokio::test]
async fn captures_metrics() -> TestResult<()> {
    use wireframe::metrics::{Direction, FRAMES_PROCESSED, inc_frames};

    let mut obs = obs_handle();
    obs.clear();

    metrics::with_local_recorder(obs.recorder(), || {
        inc_frames(Direction::Inbound);
    });

    obs.snapshot();
    assert_eq!(
        obs.counter(FRAMES_PROCESSED, &[("direction", "inbound")]),
        1
    );
    Ok(())
}
```

## Implementation notes

- Add codec-aware helpers (for example, `drive_with_codec_frames`) that accept
  `F: FrameCodec` and return `F::Frame` values for tests that need protocol
  metadata.
- Provide codec-aware `encode_frames` and `decode_frames` helpers that return
  `io::Result` on failures instead of panicking.
- Keep the length-delimited helpers so existing tests that use raw frame bytes
  remain compatible.
- Add fixture helpers for default and example codecs, including invalid frames
  used by codec error tests.
- Implement the observability harness and expose it via an `rstest` fixture in
  `wireframe_testing::observability`.

## Proposed enhancements

### Codec-aware frame encoding and decoding

Proposed codec-aware helpers make it easy to build fixtures or inspect raw
bytes:

This proposed enhancement stays `rust,ignore` because the codec-aware helper
signatures have no bodies and are not implemented yet.

<!-- tested-example: wireframe-testing-crate-014 -->
```rust,ignore
use std::io;
use wireframe::codec::FrameCodec;

pub fn encode_frames<F>(codec: &F, frames: Vec<F::Frame>) -> io::Result<Vec<u8>>
where
    F: FrameCodec;

pub fn decode_frames<F>(codec: &F, bytes: Vec<u8>) -> io::Result<Vec<F::Frame>>
where
    F: FrameCodec;
```

These helpers should return an error when trailing bytes remain in the buffer
after the last frame, so tests can detect partial or malformed streams.
