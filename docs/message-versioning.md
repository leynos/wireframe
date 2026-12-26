# Message versioning and compatibility

The proposal to add a version field to Wireframe's envelope is superseded. Even
an optional field can change bytes that an existing peer expects.
[Roadmap item 18.2](roadmap.md#182-message-versioning) tracks this design.

## Selecting a layout

Use the version source the peer defines. A codec can expose a header value, a
handshake can establish capabilities, or a session phase can select the only
legal layout. A protocol with a single layout needs no version field or
negotiation exchange.

For example, a MySQL client and server can negotiate whether a field appears.
Check both forms against independent bytes. In the absent case, the next field
must begin at exactly the offset the peer expects.

## Dispatch and replies

Select the request type before decoding dependent fields. Reject an unsupported
combination according to the protocol. Convert a validated request into an
application type only where the conversion preserves its meaning. Use the
negotiated layout again when constructing the reply.

See the [router design][layout] for the proposed typed path and
[frame metadata](frame-metadata.md) for the existing packet interface.

[layout]: rust-binary-router-library-design.md#declarative-decoding-of-specified-protocols
