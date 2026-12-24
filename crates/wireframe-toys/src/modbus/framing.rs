//! Bounded Modbus TCP framing for the native adapter boundary.
//!
//! The decoder validates the protocol identifier and declared length as soon
//! as the six-byte prefix is available, before it waits for the remaining
//! frame bytes. The maximum Modbus TCP frame is 260 bytes, which is the
//! default inbound and outbound cap this framing advertises.

use std::num::NonZeroUsize;

use bytes::BytesMut;
use wireframe::adapter::{Decoded, FrameLimits, NativeDecoder, NativeEncoder, NativeFraming};

use super::frame::{
    ModbusFrameError,
    ModbusRequestFrame,
    ModbusResponseFrame,
    decode_request,
    encode_response,
};

/// Largest complete Modbus TCP frame: six-byte prefix plus a 254-byte body.
pub const MAX_FRAME_BYTES: usize = 260;

/// Decoder that turns bounded bytes into complete request frames.
#[derive(Clone, Copy, Debug, Default)]
pub struct ModbusDecoder;

impl NativeDecoder for ModbusDecoder {
    type Frame = ModbusRequestFrame;
    type Error = ModbusFrameError;

    fn decode(
        &mut self,
        src: &mut BytesMut,
    ) -> Result<Decoded<ModbusRequestFrame>, ModbusFrameError> {
        decode_request(src).map(|frame| frame.map_or(Decoded::NeedMoreBytes, Decoded::Frame))
    }
}

/// Encoder that writes response frames.
#[derive(Clone, Copy, Debug, Default)]
pub struct ModbusEncoder;

impl NativeEncoder for ModbusEncoder {
    type Frame = ModbusResponseFrame;
    type Error = ModbusFrameError;

    fn encode(
        &mut self,
        frame: ModbusResponseFrame,
        dst: &mut BytesMut,
    ) -> Result<(), ModbusFrameError> {
        encode_response(&frame, dst)
    }
}

/// Framing factory carrying the byte caps enforced by the driver.
#[derive(Clone, Copy, Debug)]
pub struct ModbusFraming {
    /// Inbound and outbound caps.
    limits: FrameLimits,
}

impl Default for ModbusFraming {
    fn default() -> Self {
        let cap = NonZeroUsize::new(MAX_FRAME_BYTES).unwrap_or(NonZeroUsize::MIN);
        Self {
            limits: FrameLimits::new(cap, cap),
        }
    }
}

impl ModbusFraming {
    /// Build framing with explicit byte caps.
    #[must_use]
    pub const fn with_limits(limits: FrameLimits) -> Self { Self { limits } }
}

impl NativeFraming for ModbusFraming {
    type Inbound = ModbusRequestFrame;
    type Outbound = ModbusResponseFrame;
    type Decoder = ModbusDecoder;
    type Encoder = ModbusEncoder;

    fn decoder(&self) -> ModbusDecoder { ModbusDecoder }

    fn encoder(&self) -> ModbusEncoder { ModbusEncoder }

    fn limits(&self) -> FrameLimits { self.limits }
}
