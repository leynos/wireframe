# Current Bincode coupling and wire obligations

This inventory records the checkout at `fb5c8019`. It is a source and
dependency inventory for issue #1120. It does not choose a replacement or
establish that a third-party peer uses any particular Wireframe encoding.

## Dependency graph

The root `wireframe` package lists Bincode 2.0.1 as an unconditional normal
dependency, with its `serde` feature enabled. `serde` is also an unconditional
normal dependency. The default feature `serializer-bincode` is an empty marker,
and the dependency is not optional. Turning off default features therefore does
not produce a Bincode-free `wireframe` dependency. `serializer-serde` gates the
Serde bridge APIs, while the Bincode dependency and its Serde feature remain
present in every build.

`wireframe_testing` is separately published and lists Bincode as a direct
normal dependency. Its public `drive_with_bincode` helper and its examples use
that dependency. It also depends on `wireframe`. `wireframe-loom` does not add
Bincode as a normal dependency.
`cargo tree --workspace --all-features --locked --offline --invert bincode`
shows the normal path through both published packages and Bincode's use in the
workspace dev-dependency graph.

The lockfile contains Bincode and `bincode_derive`. Removing the root
dependency alone would not remove Bincode from the published testing companion
or its helper API. The package graph and user-visible helper surface both need
an explicit disposition before a claim that the published workspace no longer
requires Bincode.

## Source coupling

### Messages, envelopes, and serializer adapters

- `src/message.rs` defines the compatibility `Message` trait as
  `bincode::Encode + for<'de> bincode::BorrowDecode<'de, ()>`. Its default
  `to_bytes` uses standard Bincode encoding, and `from_bytes` uses a bounded
  Bincode decode configuration. `EncodeWith` and `DecodeWith` are project-owned
  adapter ports, but their blanket compatibility implementations still route
  `Message` through those Bincode methods.
- `src/serializer.rs` exposes a generic `Serializer`, but the bundled
  `BincodeSerializer` is the `FrameMetadata` implementation for the default
  `Envelope`. The optional Serde bridge has its own Bincode encode/decode
  calls. Its erased error surface does not remove Bincode from the package
  graph.
- `src/app/envelope.rs` derives Bincode `Encode` and `Decode`. This is the
  existing default packet representation, with a `u32` route, optional `u64`
  correlation value, and payload bytes. Its presence does not make it a
  required representation for a custom `FrameCodec` or serializer.
- Client request and pool bounds, examples, and test fixtures use Bincode
  traits in many places. They are source migrations if those bundled paths
  move. They do not prove that an external peer expects Bincode.

### Preambles

`src/preamble/` has both a Bincode convenience API and a serializer-independent
decoder seam. `PreambleDecoder` returns the project-owned
`PreambleDecodeStep<T, R>` states `Complete`, `NeedMore`, `Reject`, and
`Malformed`, and the framework-owned reader enforces a 1 KiB input cap before
buffer growth. The public `read_preamble`, `write_preamble`, and
`decode_bincode_prefix` helpers are specifically Bincode-bound.

The helper's wire configuration is big-endian with fixed-width integers. Its
decode budget follows Bincode's accounting and is not a general bound on custom
decoder work or type-specific resources. `Preamble`, the client preamble
builder, `ClientError::PreambleEncode`, and the server's legacy decode-failure
callback expose Bincode traits or errors. `PreambleRejection` retains the raw
Bincode diagnostic only when the Bincode path produced one. Typed preamble
registration and rejection reasons already exist, so a migration must preserve
the distinction between input shortfall, malformed input, framework limit
refusal, consumer rejection, and I/O failure without fabricating a Bincode
error.

### Fragments

`src/fragment/payload.rs` defines the bundled marker as four bytes `FRAG`,
followed by a two-byte big-endian encoded-header length, Bincode standard
encoding of `FragmentHeader`, then the raw fragment payload. `FragmentHeader`,
`MessageId`, and `FragmentIndex` derive Bincode traits. Decoding requires the
header parser to consume exactly the advertised header length. Fragment errors
and `FragmentAdapterError` expose Bincode encode/decode errors.

The format is framework-defined by this implementation. The repository
inventory does not establish a deployed peer obligation for this exact marker
and Bincode header. Existing consumers of the default fragment adapter may
still depend on its bytes. Capture the old bytes and identify those consumers
before changing the format. Native adapters can define peer-owned fragment
layouts under the RFC 0003 boundary rather than treating this bundled format as
universal.

The reassembler also calls `Message::from_bytes` on a completed logical
payload. It keeps an owned contiguous reassembly buffer and separately bounds
message size, concurrent partials, retained bytes, ordering, and expiry. A
serializer change does not itself replace those assembly or accounting
contracts.

## Tests, examples, and test support

The direct Bincode references occur across unit tests, integration tests,
doctests, UI fixtures, benchmark witnesses, examples, and `wireframe_testing`.
They cover several distinct roles:

- Preamble tests pin the current fixed-width big-endian bytes, incremental
  shortfall handling, exact consumption, allocation-limit classification,
  retained tail bytes, and source-chain diagnostics.
- Fragment tests pin round trips, header length mismatch and truncation, and
  reassembly behaviour using the current Bincode-derived header.
- Serializer and codec tests cover the default Bincode path alongside custom
  serializers and codecs. The shared-output witness in `wireframe_testing`
  exercises the production serializer-to-codec boundary.
- `examples/packet_enum*` includes a Bincode preflight reader that validates
  counts and lengths before Bincode can reserve container capacity. Other
  examples demonstrate default Bincode envelopes or message derives.
- `wireframe_testing::drive_with_bincode` is an explicit convenience helper.
  Its presence is separate from generic raw-payload helpers and from the RFC
  0008 external-peer harness contract.

The whole-workspace textual search is intentionally broad and includes
historical prose. A source hit is not evidence that a code path is active in a
published default build. The dependency graph above and the listed public APIs
are the evidence for mandatory dependency coupling.

## Peer-owned bytes and evidence limits

The terms of reference state that peer specifications determine transmitted
bytes. The binary router design's conformance section requires independent
fixture provenance, expected typed values, and independently established reply
bytes. A self-round-trip is insufficient.

For the first native cases, the contract is concrete at the protocol boundary:

- Hotline uses its native 20-byte header, tagged fields, and split-message
  behaviour. Preserve transaction identity, reply type, and status. The pinned
  `mxd` fixtures are an oracle candidate with licence and provenance recorded;
  mxd must not become a production dependency.
- Modbus TCP uses the native MBAP transaction and unit identifiers and network
  byte order. The read request, successful reply, and exception reply are
  independent vectors. Vary transaction and unit values independently,
  including present zero and maximum identifiers. Do not duplicate the function
  tag.
- A native declaration must support a handler-selected response that differs
  from the request type without an intermediate Bincode `Envelope`.

The current source proves how Wireframe's bundled Bincode envelope, preamble,
and FRAG format are encoded. It does not prove which of those bytes any actual
Hotline or Modbus peer uses. For those protocols, native spec-derived or
independently sourced vectors are the wire evidence. A transition for a
deployed Wireframe-owned format needs a fixture and an explicit compatibility
disposition before it is treated as safe.

## Decision and roadmap reconciliation

- ADR 0004 assigns framing and frame metadata to pluggable codecs. A codec's
  native frame bytes are independent of the default Bincode message adapter.
- Accepted ADR 0005 defines project-owned `EncodeWith`, `DecodeWith`, and
  `DeserializeContext` seams while retaining an explicit legacy Bincode
  compatibility adapter. It does not demonstrate that the current blanket
  `Message` model is Bincode-free.
- Accepted ADRs 0008 and 0009 define shared byte ownership and migration
  policy. ADR 0009's 2026-12-23 addendum permits alpha callers to migrate
  together, adds no Bincode-only compatibility shim or automatic sunset, and
  keeps Bincode as the historical control until reviewed equivalent evidence
  exists.
- Accepted ADR 0010 keeps the actor packet-oriented and the codec driver as
  sole owner of transport-frame emission. ADR 0030 Option A, accepted on
  2026-12-23, removes only the contract-forced serializer materialization for
  already-shared payloads. A freshly encoded Bincode payload still writes `P`
  bytes once. Neither decision authorizes direct serialization into a writer.
- The #538 plan is explicitly marked draft and says ADRs 009 and 0030 supersede
  its original Bincode writer proposal. Revise it after #1120 and disposition;
  do not infer a production backend choice from the draft writer sketch.
- Proposed RFC 0003 and proposed ADR 0033 define the direction for native
  protocol frames and typed requests without mandatory `Envelope` or Bincode
  traits. RFC 0007 supplies separate budget, ownership, assembly, and work
  constraints. RFC 0008 requires independent external byte oracles. These
  records inform the spike but remain proposed where their status says so.
- Roadmap 11.1.1 covers internal packet payload storage. Item 11.1.2 covers
  shared serializer output, with 11.1.2.1 expressly blocked on #1120 and a
  recorded decision. Item 12.2.1 owns client hook editing. Native declaration
  proof is phase 21, including 21.1.4, then integrated exchange work follows.
  These are distinct delivery slices.
- #1135 ratifies ADR 0030 Option A and the initial dispatch contract. It keeps
  T3–T7 binding, treats T1–T2 as provisional timing references, requires a
  backend decision after the spike, and says native callers can move together
  during alpha while preserving peer bytes.
- #1133 is deferred Option B planning. It needs the measured boundary between
  final encoded storage and the sole writer, including framing copies, retained
  storage across partial writes, vectored output, and scalar fallback. It
  begins after #1120 closes and a maintainer records the disposition. It
  creates no current writer implementation commitment.

This file establishes the inventory inputs for #1120. It does not close
downstream issues, approve Deku, or claim a Bincode replacement equivalent.
