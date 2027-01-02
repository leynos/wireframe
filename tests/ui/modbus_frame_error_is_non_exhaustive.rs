//! `ModbusFrameError` requires a wildcard arm in a downstream match.
//!
//! The enum is `#[non_exhaustive]` so a later frame error can be added without
//! a breaking change. A downstream exhaustive match over today's variants must
//! therefore be rejected.
use wireframe_toys::modbus::frame::ModbusFrameError;

fn describe(error: ModbusFrameError) -> &'static str {
    match error {
        ModbusFrameError::InvalidProtocolId(_) => "invalid protocol id",
        ModbusFrameError::LengthOutOfRange(_) => "length out of range",
        ModbusFrameError::PduLengthOutOfRange(_) => "pdu length out of range",
    }
}

fn main() { let _ = describe; }
