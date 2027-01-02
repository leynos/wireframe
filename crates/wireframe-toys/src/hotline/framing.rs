//! Bounded Hotline transaction framing for the native adapter boundary.
//!
//! The driver obtains a decoder and encoder from the same framing factory.
//! The driver enforces the byte limits supplied by that factory.

use std::num::NonZeroUsize;

use bytes::BytesMut;
use wireframe::adapter::{Decoded, FrameLimits, NativeDecoder, NativeEncoder, NativeFraming};

use super::frame::{
    HotlineFrameError,
    HotlineRequestFrame,
    HotlineResponseFrame,
    MAX_TRANSACTION_PAYLOAD,
    TRANSACTION_HEADER_LEN,
    decode_request,
    encode_response,
};

/// Largest complete Hotline frame the toy admits.
pub const MAX_FRAME_BYTES: usize = TRANSACTION_HEADER_LEN + MAX_TRANSACTION_PAYLOAD;

/// Decoder turning bounded bytes into complete inbound transactions.
#[derive(Clone, Copy, Debug, Default)]
pub struct HotlineDecoder;

impl NativeDecoder for HotlineDecoder {
    type Frame = HotlineRequestFrame;
    type Error = HotlineFrameError;

    fn decode(
        &mut self,
        src: &mut BytesMut,
    ) -> Result<Decoded<HotlineRequestFrame>, HotlineFrameError> {
        decode_request(src).map(|frame| frame.map_or(Decoded::NeedMoreBytes, Decoded::Frame))
    }
}

/// Encoder writing outbound Hotline transactions.
#[derive(Clone, Copy, Debug, Default)]
pub struct HotlineEncoder;

impl NativeEncoder for HotlineEncoder {
    type Frame = HotlineResponseFrame;
    type Error = HotlineFrameError;

    fn encode(
        &mut self,
        frame: HotlineResponseFrame,
        dst: &mut BytesMut,
    ) -> Result<(), HotlineFrameError> {
        encode_response(frame, dst)
    }
}

/// Framing factory carrying the byte caps enforced by the driver.
#[derive(Clone, Copy, Debug)]
pub struct HotlineFraming {
    /// Inbound and outbound caps.
    limits: FrameLimits,
}

impl Default for HotlineFraming {
    fn default() -> Self {
        let cap = NonZeroUsize::new(MAX_FRAME_BYTES).unwrap_or(NonZeroUsize::MIN);
        Self {
            limits: FrameLimits::new(cap, cap),
        }
    }
}

impl HotlineFraming {
    /// Build framing with explicit caps.
    #[must_use]
    pub const fn with_limits(limits: FrameLimits) -> Self { Self { limits } }
}

impl NativeFraming for HotlineFraming {
    type Inbound = HotlineRequestFrame;
    type Outbound = HotlineResponseFrame;
    type Decoder = HotlineDecoder;
    type Encoder = HotlineEncoder;

    fn decoder(&self) -> HotlineDecoder { HotlineDecoder }

    fn encoder(&self) -> HotlineEncoder { HotlineEncoder }

    fn limits(&self) -> FrameLimits { self.limits }
}
