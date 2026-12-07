# Architectural decision record (ADR) 021: bound concurrent message assemblies

## Status

Accepted.

`MessageAssemblyState` bounds the number of concurrently in-flight assemblies,
charges a fixed per-entry cost against the aggregate budgets, keeps running
byte totals instead of rescanning, and evicts by a start-time index instead of
a full scan. The change is implemented by issue
[#830](https://github.com/leynos/wireframe/issues/830).

## Date

2026-11-22.

## Context and problem statement

`MessageAssemblyState` accepted a first frame for any number of distinct
`MessageKey` values and retained every partial assembly until it completed or
timed out. Two properties combined into a denial-of-service vector:

- the aggregate budgets compared only buffered payload and metadata bytes, so a
  first frame with empty metadata and an empty body added an assembly that
  counted as zero bytes against both budgets; and
- every first frame called `purge_expired_at`, which walked every assembly, and
  `total_buffered_bytes` rescanned the map on every admission, every
  continuation, and every memory-pressure check.

A peer could therefore keep adding cheap, empty assemblies within the timeout
window while each later frame paid O(n) work, giving quadratic CPU cost without
ever crossing a byte-pressure threshold. This is algorithmic complexity
exhaustion (CWE-407). It is the message-assembler counterpart of the fragment
reassembler cap in [#543](https://github.com/leynos/wireframe/issues/543) and
its expiry scan in [#829](https://github.com/leynos/wireframe/issues/829).

## Decision drivers

- Aggregate budgets must bound the state the connection actually retains, not
  only the bytes a peer happens to carry.
- Per-frame work must not grow with the number of buffered assemblies.
- The server path must be protected by default, while a directly constructed
  `MessageAssemblyState` keeps its existing uncapped behaviour.
- Existing error precedence must survive: duplicate keys, malformed
  declarations, size limits, and single-frame messages keep their current
  outcomes.

## Options considered

### Option A: cap, per-entry charge, running totals, and a deadline index

Reject a first frame that would exceed a configurable concurrent-assembly cap.
Charge a fixed per-entry cost against the aggregate budgets. Maintain payload
totals and a start-time index incrementally as assemblies are inserted,
appended, completed, or evicted.

### Option B: concurrent-assembly cap only

Bound the number of assemblies without changing the byte accounting. Empty
assemblies remain free until the cap is reached, and the per-frame scans remain.

### Option C: per-entry charge only

Make empty assemblies cost budget without bounding their count. A sufficiently
large budget still permits many entries, and the O(n) scans remain.

### Option D: keep scanning and tighten the byte budgets

Retain the existing implementation and lower the aggregate limits. The
quadratic work remains reachable within any non-zero budget, and legitimate
payloads lose headroom.

| Topic                      | Option A | Option B | Option C | Option D |
| -------------------------- | -------- | -------- | -------- | -------- |
| Bounds empty assemblies    | Yes      | Yes      | No       | Partly   |
| Removes per-frame scans    | Yes      | No       | No       | No       |
| Bounds CPU per frame       | Yes      | No       | No       | No       |
| Preserves payload headroom | Yes      | Yes      | Yes      | No       |
| Changes default behaviour  | Server   | Server   | Server   | All      |

_Table 1: Trade-offs between the considered options._

## Decision outcome

Option A is adopted.

### Per-entry charge

`MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES` is 64 bytes. The charged total is the
retained payload and metadata plus one fixed charge per live buffered assembly;
streaming partials retain no payload and are excluded:

```text
total_charged_bytes = total_buffered_bytes + buffered_count × 64
```

Admission and memory-pressure checks use the charged total. A new first frame
charges its metadata, its body, and one overhead; a continuation charges only
the incoming body because the entry already exists. `total_buffered_bytes`
remains the exact retained payload, and its public meaning does not change.
Aggregate arithmetic is checked: a total that `usize` cannot represent is
rejected as an overflow instead of saturating. The connection budget is checked
first; when neither aggregate budget is configured, the overflow is reported as
`ConnectionBudgetExceeded` with `attempted: usize::MAX` and
`limit: NonZeroUsize::MAX`. The payload ledger itself uses `bytebudget` through
a crate-private adapter, which applies the same checked conversion and release
discipline to the `usize`/`u64` boundary.

### Concurrent-assembly cap

The server path caps concurrent assemblies at 64 by default, matching the
fragment reassembler's concurrency cap.
`WireframeApp::max_concurrent_assemblies` overrides it, and `NonZeroUsize::MAX`
is effectively unbounded. The cap is checked on a new first frame only, after
the duplicate-key, declared-total, and size-limit checks and after the
single-frame return. A rejection reports
`MessageAssemblyError::TooManyConcurrentAssemblies` with the key, the attempted
count, and the limit. Directly constructed `MessageAssemblyState` values are
uncapped unless `with_max_concurrent_assemblies` is called.

### Incremental accounting and expiry

A private `AssemblyTracker` owns the buffered assembly map, the running payload
total, and a `BTreeSet<(Instant, MessageKey)>` holding one deadline record per
live buffered partial. Streaming partials, which retain no payload, keep a
separate `BTreeSet<(Instant, StreamingAssemblyId)>` deadline index. Both sweeps
walk only the expired prefix, so neither scans a map. Admission enforces the
timeout for both indexes, but it cannot deliver a streaming identity to the
consumer waiting on that body, so an identity evicted during admission is
queued and returned by the next reporting purge, exactly once. Every insert,
append, take, and purge updates the map, the total, and the index as one step.
Expiry reads the earliest record and removes entries while their age has
reached the timeout, so an idle purge costs O(1) and a sweep costs time
proportional to the number evicted. The expiry predicate is unchanged: an
assembly expires when `now.saturating_duration_since(started_at) >= timeout`.

One `MessageAssemblyState` owns both paths because the concurrency cap and the
aggregate budgets are connection-wide: a split would need shared mutable access
to the same counters, and separate owners could admit past the cap or charge
the same bytes twice. The buffered and streaming paths stay in separate modules
(`state_flow.rs` and `streaming_state.rs`) and share only the state's helpers.

### Consequences

- Empty buffered assemblies are no longer free, and the number of concurrent
  assemblies is bounded on the default server path. Empty streaming partials
  carry no entry charge, but they still count towards the cap.
- Admission, continuation, completion, and pressure checks no longer scan the
  map.
- Direct `MessageAssemblyState` constructors remain uncapped, so a direct
  caller keeps its previous behaviour and needs no opt-out. Server callers
  receive the default cap of 64 and must raise it to allow more concurrent
  assemblies on a connection.
- `MessageAssemblyError` gains a variant, which is a compile-time break for
  exhaustive downstream matches, consistent with ADR 015.
- A configuration whose per-connection or in-flight budget is smaller than
  64 bytes can no longer admit any buffered partial; single-frame messages and
  streaming partials bypass the assembly budget check, so they are unaffected.
  The derived defaults in `default_memory_budgets` are far above that floor.
- A continuation whose header length disagrees with its payload still retains
  its partial, as before the cap. That is deliberate compatibility behaviour: a
  peer can already hold a cap slot by not sending a continuation, so retention
  adds no new flood vector.

## Addendum (2026-12-04): checked aggregate admission

Issue [#991](https://github.com/leynos/wireframe/issues/991) closes a numeric
inconsistency at extreme inputs. Nothing in the decision outcome changes; this
addendum narrows the arithmetic policy stated under "Per-entry charge".

- Superseded wording: "Arithmetic saturates rather than wrapping." Read it as
  describing only the fallback in the public `total_charged_bytes` accessor on
  a ledger that admission did not produce. Arithmetic that decides admission is
  checked. A total that `usize` cannot represent is refused rather than
  saturated to the limit, because saturating to `NonZeroUsize::MAX` would admit
  the very total the limit cannot express.
- Added detail: the charged total (`payload + count × 64`) and the incoming
  first-frame charge (`metadata + body + 64`) use checked multiplication and
  addition. An unrepresentable result reaches admission as a refusal, never as
  a saturated value, and the running total cannot erase the overflow before the
  check receives it.
- Added detail: any aggregate refusal on a continuation, including an
  unrepresentable total, frees the partial assembly. This preserves the
  documented continuation-abort behaviour.

Admission compares a checked sum with each configured limit. Equality is
admitted, one byte beyond is rejected, and an unrepresentable total is rejected
even when the limit is `NonZeroUsize::MAX`. When both limits apply, the
connection budget is reported first, matching the comparison order. The
overflow report carries `attempted: usize::MAX` and maps to an existing error
variant:

| Configured budgets       | Overflow report                                      |
| ------------------------ | ---------------------------------------------------- |
| Connection only          | `ConnectionBudgetExceeded` with the connection limit |
| Connection and in-flight | `ConnectionBudgetExceeded` with the connection limit |
| In-flight only           | `InFlightBudgetExceeded` with the in-flight limit    |
| Neither                  | `ConnectionBudgetExceeded` with `NonZeroUsize::MAX`  |

_Table 2: Overflow mapping for each aggregate-budget configuration._

The final row is a deliberate fail-closed policy: a directly constructed state
with no aggregate budget still refuses an unrepresentable charged total, and
reports the maximum limit because no configured limit can express it. This is
an observable behaviour change at extreme inputs, but not an API break; the
error variants and their `Display` text are unchanged. The public
`total_charged_bytes` accessor keeps its `usize` signature. It reports a
representable total for any state admission produced; a directly seeded ledger
falls back to `usize::MAX`, and debug builds assert the invariant first.

Admission sweeps expired assemblies before it decides, as the "Incremental
accounting and expiry" section describes. A refusal is therefore transactional
relative to the post-sweep state: a refused first frame inserts nothing and
charges nothing, while the sweep it performed stands. A refused continuation
frees its partial, as the continuation-abort rule already specifies. Treating
the refusal as a rollback to the pre-sweep state would require restoring
evicted assemblies and is not the intended reading. This interpretation is
stated for the ticket owner's confirmation in the pull request for
[#991](https://github.com/leynos/wireframe/issues/991).

The byte-budget adoption tracked by
[#988](https://github.com/leynos/wireframe/issues/988) must preserve these
semantics. This correction does not depend on that refactor. The
metadata-coverage fix in [#825](https://github.com/leynos/wireframe/issues/825)
remains separate work, and
[#595](https://github.com/leynos/wireframe/issues/595) covers equality and
expiry-test gaps.

## Addendum (2026-12-04): retained payload ledger

Issue [#988](https://github.com/leynos/wireframe/issues/988) moves the retained
payload total onto the `bytebudget` `ByteBudget` primitive through a
crate-private adapter. The checked admission contract above is unchanged: the
adapter enforces `used <= limit`, converts between `usize` and the primitive's
`u64` domain with checked arithmetic, and leaves protocol limits, error
categories, expiry, and the per-entry charge in Wireframe. Uncapped ledgers use
the `usize` domain as their limit, so an unrepresentable total is still refused
with the mapping in Table 2.

## References

- [#543](https://github.com/leynos/wireframe/issues/543): fragment reassembler
  concurrent-partial cap.
- [#829](https://github.com/leynos/wireframe/issues/829): fragment reassembler
  expiry scan.
- [#830](https://github.com/leynos/wireframe/issues/830): this change.
- [#991](https://github.com/leynos/wireframe/issues/991): checked aggregate
  admission.
- [#987](https://github.com/leynos/wireframe/issues/987): NIH tracker for this
  change.
- [#988](https://github.com/leynos/wireframe/issues/988): byte-budget
  adoption; must preserve the checked semantics.
- [#825](https://github.com/leynos/wireframe/issues/825): metadata-inclusive
  size cap.
- [#595](https://github.com/leynos/wireframe/issues/595): equality and
  expiry-test gaps.
- [ADR 002](adr-0002-streaming-requests-and-shared-message-assembly.md):
  shared message assembly.
- [ADR 015](adr-0015-declared-total-body-length-is-authoritative.md): the
  declared total is authoritative.

