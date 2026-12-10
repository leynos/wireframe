# Architectural decision record (ADR) 026: configure message assembly independently of fragmentation

## Status

Accepted (2026-12-04).

`WireframeApp::message_assembly` takes a `MessageAssemblyConfig` that sets the
largest assembled message and the expiry of an incomplete one for an installed
`MessageAssembler`, whether or not transport fragmentation is enabled. Expired
assemblies are counted by `wireframe_message_assemblies_expired_total`. The
change is implemented by issue
[#1019](https://github.com/leynos/wireframe/issues/1019).

## Date

2026-12-04.

## Context and problem statement

When a `MessageAssembler` was installed, the largest assembled message and the
assembly expiry were taken from the transport-fragmentation configuration. With
fragmentation disabled they were derived from the codec's `max_frame_length`:
sixteen times the frame length, and thirty seconds. No builder method set
either value.

A protocol with small wire frames and large logical messages, behind a peer
that does not speak Wireframe's fragment format, therefore had two poor choices:

- report its logical message size as the codec's `max_frame_length`, which also
  sizes the per-connection read buffer and every budget derived from it; or
- enable Wireframe's own `FRAG` format purely to reach the two settings, which
  its peers cannot produce.

`memory_budgets` did not help, because a per-message budget could only lower
the derived cap. The expiry could not be chosen at all, so a consumer that
needed a different deadline had to carry its own, checked only when the next
frame arrived. An expired assembly was purged silently.

The motivating consumer is a Hotline server, but the shape is general: MySQL
continuation packets, AMQP 0-9-1 content bodies, HTTP/2 header blocks,
WebSocket fragments, DNP3, and IEC 104 all separate the largest wire frame from
the largest logical message.

## Decision drivers

- `max_frame_length` should mean the largest single wire frame and nothing
  else.
- An application that states a limit should get that limit, without also
  having to restate every budget derived from the frame length.
- An explicit memory budget is an operator's stated bound and must never be
  widened by another setting.
- A partial message holds budget bytes and a concurrent-assembly slot, so its
  lifetime must stay bounded.
- Existing applications must keep their current limits without change.
- The step must be narrow enough for the reservation kernel of
  [RFC 0007](../rfcs/rfc-0007-budgets-scheduling-and-assembly.md) to absorb
  later.

## Options considered

### Option A: a `MessageAssemblyConfig` value on the builder

Add one configuration value carrying the size cap, the expiry, and the existing
concurrent-assembly cap. Each field is optional and an unset field keeps
today's derivation.

### Option B: two more builder methods beside `max_concurrent_assemblies`

Add `max_assembled_message_size` and `assembly_expiry` directly to
`WireframeApp`. This is the smallest surface, but it spreads three related
settings across unrelated builder methods and gives RFC 0007 no single value to
replace.

### Option C: let `memory_budgets` raise the cap

Treat `bytes_per_message` as authoritative when it exceeds the derived cap.
This changes the meaning of an existing setting for applications that already
configure budgets, and it still offers no expiry.

### Option D: allow fragmentation settings without the fragment format

Split `FragmentationConfig` so that its size and timeout fields apply while the
`FRAG` format stays off. This keeps the coupling the issue set out to remove.

| Topic                             | Option A | Option B | Option C | Option D |
| --------------------------------- | -------- | -------- | -------- | -------- |
| Sets the size cap                 | Yes      | Yes      | Yes      | Yes      |
| Sets the expiry                   | Yes      | Yes      | No       | Yes      |
| Leaves existing settings' meaning | Yes      | Yes      | No       | No       |
| One value for RFC 0007 to absorb  | Yes      | No       | No       | No       |
| Separates assembly from `FRAG`    | Yes      | Yes      | Yes      | No       |

_Table 1: Options for configuring message assembly._

## Decision outcome

Adopt option A.

### Precedence

For the size cap and the expiry, the value in force is the first of:

1. the explicit `MessageAssemblyConfig` value;
2. the transport-fragmentation value (`max_message_size` or
   `reassembly_timeout`), when fragmentation is enabled; and
3. the frame-derived default: sixteen times the clamped `max_frame_length`, or
   thirty seconds.

The explicit cap replaces the derived one, so it may be larger or smaller. The
configuration applies only when a `MessageAssembler` is installed, and it never
changes `max_frame_length` or the read buffer that length sizes.

`WireframeApp::max_concurrent_assemblies` remains and writes the same
configuration value. `WireframeApp::message_assembly` replaces the whole value.

### Interaction with memory budgets

An explicit `MemoryBudgets` is honoured as written. The effective per-message
limit stays the smaller of the size cap and `bytes_per_message`, and the
aggregate budgets are not adjusted. An application that sets both states both
bounds, and the stricter one applies.

Budgets that are derived rather than configured must not contradict a cap the
application did configure. When no `MemoryBudgets` is set and the explicit cap
exceeds the frame-derived per-message budget, the derived per-message budget
becomes the cap, and each derived aggregate budget becomes the larger of its
frame-derived value and four times the cap. Four is the ratio of the
frame-derived aggregate budgets (64 frames) to the frame-derived per-message
budget (16 frames), so one maximum-size message stays below the 80%
soft-pressure threshold exactly as it does today. Derived budgets are never
lowered by a smaller cap.

### The expiry is always finite

The expiry cannot be disabled. `MessageAssemblyConfig::with_expiry` takes a
`Duration` and clamps it between `MIN_MESSAGE_ASSEMBLY_EXPIRY` (1 ms) and
`MAX_MESSAGE_ASSEMBLY_EXPIRY` (24 hours).

A partial message holds its buffered bytes and one concurrent-assembly slot
until it completes or expires. Without an expiry, a peer could open assemblies
up to the cap, stall, and deny that connection any further multi-frame message
for as long as it stayed open; Wireframe has no per-connection inactivity
deadline that would end such a connection
([#1021](https://github.com/leynos/wireframe/issues/1021)). RFC 0007 likewise
requires every deadline class, including partial-frame assembly, to be finite.
A protocol with no native assembly deadline chooses a generous one, up to the
maximum, and the byte budgets and concurrent cap apply throughout.

The clamp applies to the explicit setting only. An expiry inherited from
`FragmentationConfig::reassembly_timeout` or from the thirty-second default is
used as written, because this decision must not change the limits of an
application that configures nothing new. Such a value is still a finite
`Duration` chosen by the application or by Wireframe.

The lower bound exists because the expiry is enforced before each frame is
admitted: a zero expiry would evict every partial message before its next
frame, so no multi-frame message could complete. The bounds follow the
`read_timeout_ms` precedent of clamping instead of failing.

The expiry is measured from the message's first frame, not from its most recent
one. That is unchanged.

### Observability

Every eviction increments `wireframe_message_assemblies_expired_total`, with a
`kind` label of `buffered` or `streaming`. The counter is recorded where the
assembly is removed, inside `MessageAssemblyState`, because expiry is enforced
on the admission path as well as by the reporting purge. Counting at the report
would miss buffered partials evicted during admission, and a deferred streaming
identity is reported later than it is evicted. A directly constructed
`MessageAssemblyState` records the same counter.

### Consequences

- `max_frame_length` can describe the physical frame. A consumer that inflated
  it to raise the assembly cap can restore the true value and shrink its read
  buffers.
- Applications that configure nothing keep every existing limit.
- Raising the cap without configuring budgets raises the derived connection
  and in-flight budgets too, which also bound retained fragments, queued body
  bytes, and parked messages. An application that wants a large message cap
  with tight aggregate bounds sets `memory_budgets` explicitly.
- The outbound path is unchanged. A reply larger than one wire frame still
  needs the protocol's own framing or transport fragmentation.
- `MessageAssemblyConfig` is the single value RFC 0007's limit profile can
  later replace.

## References

- Issue [#1019](https://github.com/leynos/wireframe/issues/1019).
- [ADR 002](adr-0002-streaming-requests-and-shared-message-assembly.md):
  memory-budget model.
- [ADR 015](adr-0015-declared-total-body-length-is-authoritative.md):
  declared-total rules, unchanged by this decision.
- [ADR 021](adr-0021-bound-concurrent-message-assemblies.md): the
  concurrent-assembly cap this configuration carries.
- [RFC 0007](../rfcs/rfc-0007-budgets-scheduling-and-assembly.md): budgets,
  scheduling, and assembly.
