# Architectural decision record (ADR) 022: the client frames with the server's codec contract

## Status

Accepted.

`WireframeClient` and `WireframeClientBuilder` take a frame codec type
parameter bounded by `FrameCodec`, the contract `WireframeApp::with_codec`
already accepts. The change is implemented by issue
[#1027](https://github.com/leynos/wireframe/issues/1027).

## Date

2026-12-04.

## Context and problem statement

[ADR 004](adr-0004-pluggable-protocol-codecs.md) made the server's framing
pluggable through `FrameCodec`. The client was left out: its transport was a
`Framed<T, LengthDelimitedCodec>`, and its builder exposed only the prefix
width, byte order, and maximum length of that one codec. The two ends of a
connection therefore agreed only while the server kept its default codec.

A protocol author who wrote a `FrameCodec` for a server could not reuse it to
build a client for the same protocol. The bundled Hotline and MySQL example
codecs had no Wireframe client at all, and mxd, which serves Hotline through a
custom codec, hand-rolls the client side of its tests for this reason.

## Decision drivers

- One framing definition must serve both ends of a protocol.
- The default client's type, builder defaults, and wire format must not
  change, and existing client code must compile unmodified.
- The default receive path must not gain a per-frame copy.
- [RFC 0006](../rfcs/rfc-0006-configurable-framing-primitives.md) proposes to
  replace `FrameCodec`. The client must follow whatever contract the server
  uses, not `FrameCodec` in particular.

## Options considered

### Option A: a defaulted codec type parameter bounded by `FrameCodec`

Add a trailing type parameter to the client and its builder, build the
transport from `codec.decoder()` and `codec.encoder()`, and route payloads
through the codec's own methods. Default the parameter so existing type
annotations keep their meaning.

### Option B: a client-specific framing trait

Define a second, narrower trait for client framing and adapt `FrameCodec`
implementations to it. This keeps the client independent of the server
contract, but it is the separation this decision exists to remove: an author
would still have two abstractions to satisfy.

### Option C: erase the codec behind a boxed sink and stream

Store `Box<dyn Sink>` and `Box<dyn Stream>` so the client type does not change.
This hides the codec from the type system, adds an allocation and dynamic
dispatch to every frame, and prevents `client.codec()` from returning the
caller's own type.

### Option D: wait for RFC 0006

Leave the client alone until the framing contract is replaced. The gap is
independent of that redesign and already costs downstream consumers a
handwritten client.

## Decision outcome

Option A.

### Type parameters

`WireframeClient<S, T, C, F = ClientCodecConfig>` and
`WireframeClientBuilder<S, P, C, F = ClientCodecConfig>` carry the codec as
`F: FrameCodec`. `WireframeClientBuilder::with_codec` replaces it and keeps
every other builder setting. `ResponseStream` gains the same trailing parameter
because it borrows the client.

### The default codec

`ClientCodecConfig` implements `FrameCodec` and is the default for `F`.
`LengthDelimitedFrameCodec` was rejected as the default for two reasons: it
frames with a fixed four-byte big-endian prefix, whereas the client builder
also offers two-byte and little-endian prefixes, and its decoder reports
truncation through the server's structured end-of-file errors, which would
change what an existing client observes.

The default codec's frame type is `BytesMut`, the type `LengthDelimitedCodec`
decodes to. The length-prefix builder methods `codec_config`,
`max_frame_length`, and `length_format`, and the accessor
`WireframeClient::codec_config`, exist only while `F` is `ClientCodecConfig`,
because they describe that codec alone.

### Payload hand-over

The client's after-receive hooks mutate the payload in place, so the receive
path needs it as `BytesMut`. `FrameCodec` gains a provided method,
`into_payload_buffer(frame) -> BytesMut`, whose default copies `frame_payload`.
The default client codec overrides it to return the decoded frame itself, so
the default receive path copies nothing; a codec whose frame owns its payload
can do the same.

### Frame limits

`send_streaming` derives its chunk size from the codec instead of from
`ClientCodecConfig`, so it respects whichever codec is installed.

`FrameCodec::max_frame_length` does not say whether it bounds the payload or
the whole frame, and existing codecs differ: the MySQL example applies it to
the payload, while a codec that prepends a sequence number may apply it to the
frame it emits. A chunk sized to `max_frame_length` would be rejected by the
second kind. `FrameCodec` therefore gains a provided method,
`max_payload_length`, that returns the largest payload `wrap_payload` can take
while the encoder still accepts the frame. Its default is `max_frame_length`,
and `send_streaming` budgets against it.

The budget also covers a wire format narrower than the configured limit. The
MySQL example's three-byte length field and a two-byte prefix on
`ClientCodecConfig` each cap a payload below a larger configured maximum, so
both report the smaller value. `ClientCodecConfig::max_frame_length_value`
still returns the configured value unchanged.

### Scope

The pooled client keeps the default codec: `connect_pool` is available only
while `F` is `ClientCodecConfig`. Correlation from frame metadata, unsolicited
frames, and client-side fragmentation are separate requests
([#1029](https://github.com/leynos/wireframe/issues/1029), [#1028](https://github.com/leynos/wireframe/issues/1028),
and [#1030](https://github.com/leynos/wireframe/issues/1030)).

### Consequences

- A codec written for `WireframeApp::with_codec` builds a client for the same
  protocol without further code.
- Code that names `WireframeClient<S, T, C>` or
  `WireframeClientBuilder<S, P, C>` still compiles, because the new parameter
  is defaulted.
- `impl` blocks and functions that must accept a client with any codec need
  the fourth parameter.
- `Debug` for `WireframeClient` reports `max_frame_length` instead of the
  `ClientCodecConfig`, because `FrameCodec` does not require `Debug`.
- When RFC 0006 replaces `FrameCodec`, the client's bound moves to the
  replacement together with the server's.

## Addendum (2026-12-24): shared legacy frame-length clamp

This addendum supplements the Frame limits section without changing its
decisions.

Issue [#992](https://github.com/leynos/wireframe/issues/992) centralizes the
64-byte to 16-MiB frame-length range in the codec module:
`ClientCodecConfig::max_frame_length` and `LengthDelimitedFrameCodec::new` both
call `clamp_frame_length`, and `WireframeApp::buffer_capacity` delegates to the
server constructor. This preserves the legacy clamping semantics, including the
1024-byte defaults and four-byte big-endian framing.

That clamp bounds the configured maximum, not the minimum size of an individual
payload. RFC 0007's proposed fallible policy construction requires invalid
resource policies to be rejected rather than silently clamped; this addendum
distinguishes the current compatibility clamp from that future requirement.

## References

- [ADR 004: pluggable protocol codecs](adr-0004-pluggable-protocol-codecs.md)
- [RFC 0006: configurable framing primitives](../rfcs/rfc-0006-configurable-framing-primitives.md)
- [Wireframe client design](../wireframe-client-design.md)
- Issue [#1027](https://github.com/leynos/wireframe/issues/1027)
