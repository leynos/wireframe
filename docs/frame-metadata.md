# Parsing frame metadata

The prepared packet router currently requires a serializer whose
`FrameMetadata::Frame` is `Envelope`. A custom codec alone cannot override it.
The [native adapter proposal](rfcs/rfc-0003-native-message-adapter-boundary.md)
lets a typed operation use the original header directly.

`FrameMetadata` allows a protocol to inspect frame headers before decoding the
entire payload. This can be useful for routing decisions when the message type
is encoded in a header field.

Implement the trait for your serializer or decoder that knows how to read the
header bytes. Only the minimal header portion should be read, returning the
frame envelope and the number of bytes consumed from the input.

```rust
use wireframe::frame::FrameMetadata;
use wireframe::app::Envelope;
use tokio_util::codec::{Decoder, Encoder};
use bytes::{Bytes, BytesMut};

struct MyCodec;
// Example only: implement the minimal Decoder/Encoder surface for docs.
impl Decoder for MyCodec {
    // Using BytesMut here mirrors LengthDelimitedCodec’s default Item.
    type Item = BytesMut;
    type Error = std::io::Error;

    fn decode(
        &mut self,
        _src: &mut BytesMut,
    ) -> Result<Option<Self::Item>, Self::Error> {
        todo!()
    }
}

impl Encoder<Bytes> for MyCodec {
    type Error = std::io::Error;

    fn encode(&mut self, _item: Bytes, _dst: &mut BytesMut) -> Result<(), Self::Error> {
        todo!()
    }
}

impl FrameMetadata for MyCodec {
    type Frame = Envelope;
    type Error = std::io::Error;

    fn parse(&self, src: &[u8]) -> Result<(Self::Frame, usize), Self::Error> {
        // read header fields here and return the full frame
        todo!()
    }
}
```

In `WireframeApp` the metadata parser is used before deserialization so routes
can be selected as soon as the header is available.

The
[bounded-layout decision record](adrs/adr-0034-bounded-typed-layouts.md#addendum-adapter-implementation-review-2027-01-01)
sets the default. A metadata parse failure is terminal unless the serializer
returns `ParseFailureDisposition::Fallback` for that error. Resource limit
refusals remain terminal.

A parse failure stops dispatch unless the metadata implementation explicitly
permits a fallback. The inbound handler asks
`FrameMetadata::parse_failure_disposition` before erasing the error type. This
keeps backend matching inside the serializer. A permitted fallback invokes full
deserialization once. A limit refusal must always return `Terminal`.

The
[bounded layout primitives](users-guide.md#bounded-fields-inside-a-native-frame)
operate within the supplied body range. The private Deku 0.21 adapter uses
byte-aligned integer operations on exact slices. Integer scratch is fixed at
one machine-independent 64-bit word. Bit fields use a forward, most significant
bit first cursor. No peer-controlled seek or collection derive runs inside the
backend. The layout session charges both measurement and emission. Callers must
reserve the final output allocation before creating it. This API does not
provide transport framing or a session scheduler.
