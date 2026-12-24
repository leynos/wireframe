# Architectural decision record (ADR) 033: shared packet payload storage for outbound fragmentation

## Status

Accepted on 2026-12-24.

The internal server and client outbound packet paths fragment one shared
`bytes::Bytes` payload instead of copying each chunk. Public fragmentation
signatures, owned frame results, wire bytes, and errors are unchanged. This
implements roadmap item `11.1.1` and applies
[ADR 008](adr-0008-zero-copy-public-byte-container.md) option B to the private
packet boundary.

## Date

2026-12-24.

## Context and problem statement

Two private paths reach the fragmenter: the server's `fragment_packet` (via
`DefaultFragmentAdapter`) and the client's `send_fragmented` (via
`ClientAssembly::fragment_outbound`). Both call `Fragmenter::fragment_bytes`,
which copies every slice into a new `Vec<u8>`, even when the batch is discarded
as a singleton. The client additionally copies after `bincode` has decoded the
serialized request into an `Envelope`.

`Fragmenter` is a public borrowed API for short-lived inputs, and
`FragmentFrame` is public and owned. Changing either would pre-empt roadmap item
`12.1` and the serializer amendment tracked by `11.1.2`.

## Decision drivers

- Remove per-chunk allocations on both private packet paths without claiming
  throughput.
- Keep public signatures, wire bytes, limits, connection state, and hooks.
- Keep one owner alive for a batch; views stay batch-local.
- Validate ranges and indices before encoding or rebuilding packets.
- Allocate one message identifier per enabled call, including singleton input.
- Use safe `Bytes` slicing only; add no dependency or unsafe code.

## Options considered

### Option A: keep copying chunks

No code change, one implementation, but leaves the copy and makes `11.1.1`
unobservable.

### Option B: change the public `Fragmenter` to return shared views

Shares bytes for every caller, but changes a public API for borrowed inputs
that may not outlive the batch and widens the task into the public migration.

### Option C: crate-private owner and views (adopted)

Keep the public borrowed path owned; add a crate-private owner holding route,
correlation, and `Bytes`, and let packet paths request views from one shared
checked walk.

## Decision outcome

Option C is adopted.

- `src/fragment/shared.rs` defines `SharedPacket` (route, optional correlation,
  and one `Bytes` value adopted from `Vec<u8>` via `Bytes::from` without
  copying; `into_fragment_parts` recovers the sole vector when unique),
  `SharedFragment` (header plus a `Bytes::slice` view), and
  `SharedFragmentBatch` (`Singleton` or `Fragmented`). A singleton creates no
  views.
- `src/fragment/plan.rs` factors the cursor walk from
  `Fragmenter::build_fragments_from`. It returns validated headers and ranges
  or the existing `SliceBounds` and `IndexOverflow` errors before either path
  reads bytes. The public path copies ranges into owned frames; the shared path
  validates every range and slices `Bytes`. `Fragmenter::with_fresh_id` keeps
  one identifier allocation per call for both paths.
- Server `fragment_packet` consumes `FragmentParts` into `SharedPacket`,
  rebuilds a singleton through `into_fragment_parts`, and otherwise encodes
  each borrowed view with `encode_fragment_payload` and rebuilds frames with
  the owner's route and correlation.
- Client `ClientAssembly::decode_outbound` returns a `SharedPacket`;
  `fragment_outbound` returns shared fragments or `None`; `send_fragmented`
  keeps the original serialized bytes for singleton sends. `FragmentMessage`
  carries route, packet correlation, and hook correlation separately so the
  owner is dropped before per-frame hooks and encoding.

### Residual copies

The decision keeps: the contiguous wire vector built by
`encode_fragment_payload`; owned frames from public `Fragmenter`; and
serializer output `Vec<u8>` until roadmap item `11.1.2`. It also leaves the
client outbound decode copy: `ClientAssembly::decode_outbound` calls
`parse_envelope`, which allocates a fresh `Envelope` payload vector instead of
borrowing the serialized frame. Shared views cover the fragment batch only,
from that decoded owner to each fragment write; the outbound path is not yet
end-to-end copy-free.

## Consequences

Views are batch-local and must not be stored on connection state. Singleton
calls still consume one message identifier, matching previous behaviour.
Validation failures return before packet reconstruction. Evidence is sampled:
pointer-sharing tests (`V1`), a `proptest` slice-`chunks` oracle (`V2`), driver
and behavioural failure tests (`V3`), and a loopback TCP capture pinned to
pre-change wire bytes (`V4`). No Kani or Verus obligation is added because no
new partition algorithm is introduced. See the
[fragmentation design](../generic-message-fragmentation-and-re-assembly-design.md)
and [developers' guide](../developers-guide.md).

## Related decisions

- [ADR 008](adr-0008-zero-copy-public-byte-container.md): shared bytes as the
  payload representation.
- [ADR 009](adr-0009-rollout-strategy-for-the-vec-u8-to-zero-copy-migration.md):
  compatibility helpers and rollout.
- [ADR 010](adr-0010-transport-frame-boundary-for-the-zero-copy-migration.md):
  codec driver as transport-frame owner.
