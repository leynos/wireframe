//! Discarding a `NativeFraming` trait result must be rejected.
//!
//! `NativeFraming::decoder`, `encoder` and `limits` are `#[must_use]` on the
//! trait, so a downstream implementation that discards a call warns.
#![deny(unused_must_use)]

use bytes::BytesMut;
use wireframe::adapter::{
    Decoded,
    FrameLimits,
    NativeDecoder,
    NativeEncoder,
    NativeFraming,
};

struct ByteDecoder;

impl NativeDecoder for ByteDecoder {
    type Frame = u8;
    type Error = std::convert::Infallible;

    fn decode(&mut self, _src: &mut BytesMut) -> Result<Decoded<u8>, Self::Error> {
        Ok(Decoded::NeedMoreBytes)
    }
}

struct ByteEncoder;

impl NativeEncoder for ByteEncoder {
    type Frame = u8;
    type Error = std::convert::Infallible;

    fn encode(&mut self, _frame: u8, _dst: &mut BytesMut) -> Result<(), Self::Error> { Ok(()) }
}

struct ByteFraming;

impl NativeFraming for ByteFraming {
    type Inbound = u8;
    type Outbound = u8;
    type Decoder = ByteDecoder;
    type Encoder = ByteEncoder;

    fn decoder(&self) -> ByteDecoder { ByteDecoder }

    fn encoder(&self) -> ByteEncoder { ByteEncoder }

    fn limits(&self) -> FrameLimits { FrameLimits::default() }
}

fn main() {
    let framing = ByteFraming;
    framing.decoder();
    framing.encoder();
    framing.limits();
}
