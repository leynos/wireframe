# Architectural decision record (ADR) 0030: removal criteria for the serializer materialization

## Status

Accepted. Payton (@leynos), performance reviewer, approved Option A on
2026-12-23. The [review record][review] records the timing exception. Copy and
allocation criteria remain binding. This decision defines success for item
`11.1.2`. Delivery remains open.

## Date

Proposed 2026-12-10. Accepted 2026-12-23.

## Context and problem statement

Epic [#284](https://github.com/leynos/wireframe/issues/284) migrates
Wireframe's outbound byte path from `Vec<u8>` to shared `bytes::Bytes` buffers.
ADR 008 requires the default codec path to move from serialization to
`wrap_payload` without materializing a fresh `Vec<u8>`. ADR 010's addendum of
2026-11-20 then stated that item `11.1.2` "removes one allocation and one copy
on the outbound default path".

The draft migration design for issue
[#538](https://github.com/leynos/wireframe/issues/538) does not deliver that
statement on the Bincode default path. Bincode must still encode a typed
message into a payload-sized buffer; the design changes the buffer from
`Vec<u8>` to `BytesMut`. Read strictly, a threshold requiring the default path
to drop to one payload copy fails a correct migration. Read loosely, it passes
a migration that changes nothing.

The measurement has the same ambiguity. `src/benchmark_counters.rs` records
`serialized` at `encode_message_frame` for every serializer output, whether or
not that output was copied. After a correct shared hand-off the recorder would
still charge `P` bytes, so the counter cannot show the removal. The outbound
copy is also not observable in any Criterion workload: the timed harness
serializes a `Vec`-holding message, whose copy remains under the same decision.

The programme therefore needs a decision record that:

- names the materialization precisely;
- separates a shared message from an encoded one;
- states the observations that prove the removal; and
- bounds the default Bincode path with a no-regression guard instead of a copy
  count it cannot meet.

## Decision drivers

- Keep the criterion anchored to accepted ADR 008, not to the draft #538 plan.
- Do not cross ADR 010's accepted transport frame boundary.
- Make the removal observable by deterministic tests, not only by timing.
- Give forwarding, proxying, and pre-encoded payloads the benefit without
  claiming one for the default Bincode user.
- Leave a measurable, falsifiable statement for roadmap item `11.1.2`.
- Require a named reviewer before the thresholds become acceptance policy.

## Requirements

### Functional requirements

- A serializer that returns a shared buffer must reach `wrap_payload` with the
  same payload address and unchanged content.
- A message that an encoding serializer must still encode must remain correct
  and must not acquire an extra payload copy.
- The criterion must survive serializer errors, both in-scope codecs, and
  payload lengths from one byte through 64 KiB.

### Technical requirements

- The shared case must record zero serializer bytes and make no payload-sized
  allocation.
- The encoded case must allocate at most one payload-sized buffer, with an
  allocation-operation count independent of payload class.
- The observation must use the production seam `encode_message_frame`; a test
  that wraps a payload directly would prove nothing about the serializer.
- Report timing uncertainty on a loaded host. Calibrate on a controlled host
  before using timing alone to block a release.

## Options considered

### Option A: remove the contract-forced copy (accepted)

Define the copy to remove as the payload-sized buffer that exists only because
`Serializer::serialize` must return an owned `Vec<u8>`, even when the message
already holds its encoded bytes in a shareable buffer.

Under this option a shared message keeps its address across the seam and
records no serializer bytes. A Bincode-encoded message still writes `P` bytes
once. That encode is inherent, not a materialization, and is guarded rather
than banned.

### Option B: require one payload copy on the Bincode default path

Require Bincode to serialize directly into the transport write buffer, so the
default path also drops to one payload copy. This needs either a fused
serializer and encoder or vectored writes that bypass `Framed`. Both cross ADR
010's packet boundary and are outside item `11.1.2`.

Defer the native equivalent. A complete native frame can reach the sole writer
once and still incur a buffering copy. After the
[Deku spike](https://github.com/leynos/wireframe/issues/1120), use its
measurements to
[plan Option B](https://github.com/leynos/wireframe/issues/1133) under
[#1119](https://github.com/leynos/wireframe/issues/1119). Compare direct
construction with vectored output and scalar fallback. This decision adds no
writer phase or implementation commitment.

### Option C: keep the existing thresholds

Keep a threshold that requires the default outbound total to fall to one
payload copy. It either fails a correct migration or is read loosely enough to
pass no change at all.

| Topic                     | Option A | Option B | Option C |
| ------------------------- | -------- | -------- | -------- |
| Respects ADR 010 boundary | Yes      | No       | Yes      |
| Observable by a test      | Yes      | Yes      | No       |
| Correct for Bincode       | Yes      | Yes      | No       |
| In `11.1.2` scope         | Yes      | No       | Yes      |

_Table 1: Trade-offs between the removal criteria._

## Decision outcome

Adopt Option A. The materialization that item `11.1.2` must remove is the
contract-forced copy.

For a serializer that returns a shared buffer, item `11.1.2` must produce all
of the following:

- the frame payload has the same address as the message's buffer;
- the content is unchanged;
- no crate-owned site records serializer bytes for the message; and
- no payload-sized allocation is made at the seam.

For a message that an encoding serializer such as Bincode must encode, the
post-migration behaviour is unchanged: it writes `P` bytes once, records that
write when the counter moves to the buffer-building site, and allocates at most
one payload-sized buffer.

Per-seam totals after item `11.1.2`:

| Seam                          | Shared message | Encoded message |
| ----------------------------- | -------------- | --------------- |
| Serializer materialization    | `0`            | `P`             |
| `Vec<u8>` to `Bytes` hand-off | `0`            | `0`             |
| Frame construction            | `0`            | `0`             |
| Transport framing copy        | `P`            | `P`             |
| Outbound total                | `P`            | `2P`            |

Beneficiaries are forwarding, proxying, and pre-encoded payloads. Default
Bincode users get no copy or allocation reduction from item `11.1.2`, and the
acceptance thresholds say so plainly.

## Goals and non-goals

- Goals:
  - State the removal in terms of an address, a byte count, and an allocation.
  - Couple the statement to roadmap item `11.1.2` so the item cannot be ticked
    while the copy survives.
  - Keep the default Bincode path from regressing while it keeps encoding.
- Non-goals:
  - Remove the Bincode encode itself.
  - Serialize directly into the transport write buffer.
  - Change `FrameCodec`, the frame boundary, or the wire format.
  - Claim a timing improvement for a change that is not observable in any
    timed workload.

## Migration plan

Item `11.1.2` carries these obligations:

1. Move `record_serialized` from the seam (`encode_message_frame` and the
   client `send_pipeline`) to the sites that build a buffer. Instrument the
   actual encoder and any materializing conversions. Charge a write once and
   never count a transfer of existing shared ownership. Delete the harness's
   explicit `record_serialized` call in
   `wireframe_testing/src/codec_benchmarks/pipeline_outbound.rs` to avoid
   double counting. The harness edit is counter-only and leaves the timed
   region unchanged, so the published captures remain valid.
2. Flip the shared-payload witness's `SERIALIZER_OUTPUT` from `Materialized` to
   `Shared` and change its serializer body to a shared hand-off. The
   `switch_tracks_roadmap_item_11_1_2` test fails if the roadmap item is ticked
   first.
3. Add a witness for the raw path `send_response_framed`, which serializes and
   sends through a caller-supplied length-delimited codec, and a no-hook client
   witness. The client hook path is a mutation path owned by roadmap item
   `12.2.1` and is not part of the no-hook claim.
4. Keep the Bincode guard green: allocation operations independent of payload
   class, and allocation bytes below `2P`. Bincode's own `encode_to_vec` meets
   the operation count by running a size pass before allocating; the decision
   states the outcome, not the mechanism. Keep this control until a reviewed
   replacement proves equivalent bounds. A size pass is allowed. A new Bincode
   writer or permanent Bincode fallback is unnecessary. The table above
   includes the measured packet framing copy. Measure native framing
   independently and preserve the peer's bytes.

## Known risks and limitations

- The shared class is observable only for serializers that can return a shared
  buffer. A custom serializer that always allocates remains materialized, and
  the witness does not cover it.
- The allocation window charges bytes requested, not bytes copied. A growing
  buffer can stay below `2P` while performing several operations; the
  operation-count guard is what catches that case.
- Timing alone cannot establish copy removal. Treat the current latency and
  throughput figures as rough references. Report inconclusive comparisons.
- Moving the counter is a production change that item `11.1.2` owns, not this
  record. Until it lands, the seam counter over-reports shared hand-offs.
- Three outbound copies remain uncounted: the serializer seam in
  `send_response_framed` until the counter move, the `tokio-util` length-prefix
  copies inside caller-supplied or third-party encoders, and the test helpers
  under `src/testkit/` and `fragmenter.rs`. The baselines document names them.

## Outstanding decisions

- [Timing calibration](https://github.com/leynos/wireframe/issues/1134)
  depends on usable Mriya runs and does not block release.
- Whether to add an instruction-count measurement tier (for example gungraun)
  to the comparison protocol. It needs a new dependency and Valgrind in the
  gate; it is not adopted here.
- The comparison itself is roadmap item `13.2.1`'s work, not this record's.

## Architectural rationale

The decision keeps two concerns separate: the frame boundary, which ADR 010
owns, and the serializer contract, which ADR 008 and ADR 009 own. It states the
removal where the copy is made, rather than where the frame is wrapped, and it
replaces an unachievable copy count on the default path with a regression guard
that can be measured. That keeps the zero-copy programme's next step honest:
shared payloads stop being copied, while typed encoding continues to do the one
write its format requires.

## Addendum, 2026-12-28

The [Deku spike](../../tools/deku-spike/README.md#recommendation) supports
implementing guarded private layouts for review. The
[delivery sequence](../../tools/deku-spike/disposition.md) keeps production
evidence separate. Check counts before allocation, charge scans and retained
storage, and treat resource refusal as terminal. Direct output requires a
validated size without backpatching. Verify shared ownership through the
default client before claiming Option A.

This conditional decision leaves the production backend, general derives,
public extensions, native dispatch and release qualification open. Option A's
thresholds still apply. The spike informs Option B planning only.

## References

[review]: ../zero-copy-benchmark-baselines.md#threshold-review-record

- [ADR 008: zero-copy public byte container](adr-0008-zero-copy-public-byte-container.md)
- [ADR 009: `Vec<u8>` migration rollout](adr-0009-rollout-strategy-for-the-vec-u8-to-zero-copy-migration.md)
- [ADR 010: transport frame boundary](adr-0010-transport-frame-boundary-for-the-zero-copy-migration.md)
- [Zero-copy benchmark baselines](../zero-copy-benchmark-baselines.md)
- [Issue #538 serializer migration plan](../execplans/issue-538-plan-zero-copy-serializer-output-migration.md)
- [Roadmap item 11.1.2](../roadmap.md)
