# v0.3.0 to v0.4.0 migration guide

The [current v0.4.0 migration guide](v0-4-0-migration-guide.md) contains the
upgrade instructions. This page preserves links to the sections in the original
guide. Follow each link for current guidance or, where that topic is not
covered there, the archived section at the commit that introduced it.

## Removed: extractors and `app_data`

See
[Removed: extractors and `app_data` in the current guide](v0-4-0-migration-guide.md#removed-extractors-and-app_data).

### Shared state

See the
[archived Shared state section](https://github.com/leynos/wireframe/blob/5b663dba96bd56bdcdb19b7f997786688fc9dac5/docs/v0-3-0-to-v0-4-0-migration-guide.md#shared-state).

### Request decoding

See the
[archived Request decoding section](https://github.com/leynos/wireframe/blob/5b663dba96bd56bdcdb19b7f997786688fc9dac5/docs/v0-3-0-to-v0-4-0-migration-guide.md#request-decoding).

### Inbound streaming

See
[Receiving an upload in the current guide](v0-4-0-migration-guide.md#receiving-an-upload).

## Fragment reassembly limits

See
[Fragment reassembly limits in the current guide](v0-4-0-migration-guide.md#fragment-reassembly-limits).

## Message assembly concurrency and entry charges

`MessageAssemblyState` now caps the number of assemblies that may be in flight
at once and charges each buffered partial a fixed 64-byte overhead against the
aggregate budgets. Streaming partials are excluded from that entry charge, but
their body chunks remain subject to the aggregate byte budgets through the
connection queue, and single-frame messages bypass the assembly budget check
entirely. The cap counts buffered and streaming partials together. The server
path defaults to 64 concurrent assemblies per connection. Raise or lower it on
the builder; `NonZeroUsize::MAX` is effectively unbounded:

<!-- tested-example: v0-3-0-to-v0-4-0-migration-guide-030 -->
```rust
use std::num::NonZeroUsize;
use wireframe::{app::WireframeApp, serializer::BincodeSerializer};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cap = NonZeroUsize::new(16).ok_or("assembly cap must be non-zero")?;
    let _app = WireframeApp::<BincodeSerializer>::new()?.max_concurrent_assemblies(cap);
    Ok(())
}
```

A directly constructed `MessageAssemblyState::new` or
`MessageAssemblyState::with_budgets` remains uncapped, preserving its previous
behaviour, unless `with_max_concurrent_assemblies` is called:

<!-- tested-example: v0-3-0-to-v0-4-0-migration-guide-031 -->
```rust
use std::{num::NonZeroUsize, time::Duration};
use wireframe::message_assembler::MessageAssemblyState;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cap = NonZeroUsize::new(16).ok_or("assembly cap must be non-zero")?;
    let _state = MessageAssemblyState::new(
        NonZeroUsize::new(1024).ok_or("message size must be non-zero")?,
        Duration::from_secs(30),
    )
    .with_max_concurrent_assemblies(Some(cap));
    Ok(())
}
```

Aggregate-budget errors now report charged `attempted` values: retained payload
plus one overhead per live buffered assembly, with a new first frame also
charged one overhead for the entry it would create. A 64-byte budget admits an
empty multi-frame first frame; metadata and body bytes require a larger budget.
A frame that exactly filled a budget in an earlier release may now exceed it.
`total_buffered_bytes` still reports exact payload bytes; use
`total_charged_bytes` when comparing against a configured budget.

`purge_expired` and `purge_expired_at` now return `PurgedAssemblies` instead of
`Vec<MessageKey>`; use `.buffered()` for the previous keys. The report also
carries the streaming identities the same call evicted, and admission no longer
removes streaming partials silently.

A first frame beyond the cap fails with the new
`MessageAssemblyError::TooManyConcurrentAssemblies`, which carries the key, the
attempted count, and the limit. `MessageAssemblyError` is not
`#[non_exhaustive]`, so adding the variant is a compile-time break for
exhaustive downstream matches; add an arm for it. The variant is also reported
through the inbound deserialization-failure policy, like other assembly
rejections. See [ADR 021](adrs/adr-0021-bound-concurrent-message-assemblies.md).

## Client error matching

See
[Error enums gained variants in the current guide](v0-4-0-migration-guide.md#error-enums-gained-variants).

## Client pool lifecycle and scheduler failures

See
[Client pool behaviour in the current guide](v0-4-0-migration-guide.md#client-pool-behaviour).

## Bounded peer decoding

See
[Decoding is bounded and exact in the current guide](v0-4-0-migration-guide.md#decoding-is-bounded-and-exact).

## Declared total body length is authoritative

See
[Declared body lengths are binding in the current guide](v0-4-0-migration-guide.md#declared-body-lengths-are-binding).

## The per-message size cap counts retained metadata

See
[The per-message size cap counts retained metadata in the current guide](v0-4-0-migration-guide.md#the-per-message-size-cap-counts-retained-metadata).

## Preamble deadline

See
[Preambles have a deadline in the current guide](v0-4-0-migration-guide.md#preambles-have-a-deadline).

## Prepared application transition

See
[The application factory runs once in the current guide](v0-4-0-migration-guide.md#the-application-factory-runs-once).

## Reuse the prepared application

See
[The application factory runs once in the current guide](v0-4-0-migration-guide.md#the-application-factory-runs-once).

## Connection lifecycle finalization

See
[Shutdown and teardown in the current guide](v0-4-0-migration-guide.md#shutdown-and-teardown).

## Update test drivers

See the
[archived Update test drivers section](https://github.com/leynos/wireframe/blob/5b663dba96bd56bdcdb19b7f997786688fc9dac5/docs/v0-3-0-to-v0-4-0-migration-guide.md#update-test-drivers).

### Start a real server with the lifecycle harness

See
[Start a test server with the lifecycle harness in the current guide](v0-4-0-migration-guide.md#start-a-test-server-with-the-lifecycle-harness).

## Benchmark allocation counting

See the
[archived Benchmark allocation counting section](https://github.com/leynos/wireframe/blob/5b663dba96bd56bdcdb19b7f997786688fc9dac5/docs/v0-3-0-to-v0-4-0-migration-guide.md#benchmark-allocation-counting).

## Copied-byte counters

See
[Copied-byte counters in the current guide](v0-4-0-migration-guide.md#copied-byte-counters).

## Install your own tracing subscriber

See the
[archived Install your own tracing subscriber section](https://github.com/leynos/wireframe/blob/5b663dba96bd56bdcdb19b7f997786688fc9dac5/docs/v0-3-0-to-v0-4-0-migration-guide.md#install-your-own-tracing-subscriber).

## Migrate byte-handling APIs

See the
[archived Migrate byte-handling APIs section](https://github.com/leynos/wireframe/blob/5b663dba96bd56bdcdb19b7f997786688fc9dac5/docs/v0-3-0-to-v0-4-0-migration-guide.md#migrate-byte-handling-apis).

### Middleware

See the
[archived Middleware section](https://github.com/leynos/wireframe/blob/5b663dba96bd56bdcdb19b7f997786688fc9dac5/docs/v0-3-0-to-v0-4-0-migration-guide.md#middleware).

### Protocol and client hooks

See
[Protocol hooks see handler responses in the current guide](v0-4-0-migration-guide.md#protocol-hooks-see-handler-responses).

Also see
[Protocol hook ownership and dispatch](v0-4-0-migration-guide.md#protocol-hook-ownership-and-dispatch)
and [Client pool behaviour](v0-4-0-migration-guide.md#client-pool-behaviour).

### Serializers

See
[Connection contexts and serializers in the current guide](v0-4-0-migration-guide.md#connection-contexts-and-serializers).

### Custom codecs

See the
[archived Custom codecs section](https://github.com/leynos/wireframe/blob/5b663dba96bd56bdcdb19b7f997786688fc9dac5/docs/v0-3-0-to-v0-4-0-migration-guide.md#custom-codecs).

## Inspect fragment metadata in const code

See the
[archived Inspect fragment metadata in const code section](https://github.com/leynos/wireframe/blob/5b663dba96bd56bdcdb19b7f997786688fc9dac5/docs/v0-3-0-to-v0-4-0-migration-guide.md#inspect-fragment-metadata-in-const-code).

## Server factory compatibility

See the
[archived Server factory compatibility section](https://github.com/leynos/wireframe/blob/5b663dba96bd56bdcdb19b7f997786688fc9dac5/docs/v0-3-0-to-v0-4-0-migration-guide.md#server-factory-compatibility).

## Protocol hooks on application responses

See
[Protocol hooks see handler responses in the current guide](v0-4-0-migration-guide.md#protocol-hooks-see-handler-responses).

## Response-producing routes and multi-packet correlation

See
[Multi-packet correlation in the current guide](v0-4-0-migration-guide.md#multi-packet-correlation).

## Decoder recovery on live connections

See
[Decoder failures in the current guide](v0-4-0-migration-guide.md#decoder-failures).

## Push queues on server connections

See
[Push queues and sessions in the current guide](v0-4-0-migration-guide.md#push-queues-and-sessions).

## Protocol hook ownership and dispatch

See
[Protocol hook ownership and dispatch in the current guide](v0-4-0-migration-guide.md#protocol-hook-ownership-and-dispatch).

## Application-owned values beneath `PreparedApp`

See
[Application-owned values beneath `PreparedApp` in the current guide](v0-4-0-migration-guide.md#application-owned-values-beneath-preparedapp).
