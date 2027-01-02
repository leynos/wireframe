//! Validate the native frame envelope before decoding a vector body.

use super::{
    Failure,
    MAX_PARAMETER_BYTES,
    layout::{Cursor, HotlineHeaderLayout, MbapHeaderLayout},
};
use crate::vectors::{Context, HotlineHeader, Protocol, Value, Vector};

pub(super) fn read_hotline_header(input: &[u8]) -> Result<HotlineHeader, Failure> {
    let mut cursor = Cursor::new(input);
    let layout = HotlineHeaderLayout::read(&mut cursor)?;
    cursor.finish()?;
    let is_reply = match layout.reply_marker {
        0 => false,
        1 => true,
        _ => return Err(Failure::InvalidEnvelope),
    };
    Ok(HotlineHeader {
        flags: layout.flags,
        is_reply,
        transaction_type: layout.transaction_type,
        transaction_id: layout.transaction_id,
        error_code: layout.error_code,
        total_size: layout.total_size,
        data_size: layout.data_size,
    })
}

pub(super) fn validate_envelope(vector: &Vector) -> Result<(), Failure> {
    match (vector.protocol, vector.context) {
        (Protocol::Hotline, Context::None) => validate_hotline_header_vector(vector),
        (Protocol::Hotline, Context::Hotline(context)) => {
            validate_hotline_body_envelope(vector, context)
        }
        (
            Protocol::ModbusTcp,
            Context::Modbus {
                transaction_id,
                unit_id,
            },
        ) => validate_modbus_envelope(vector, transaction_id, unit_id),
        _ => Err(Failure::UnsupportedLayout),
    }
}

fn validate_hotline_header_vector(vector: &Vector) -> Result<(), Failure> {
    let header = read_hotline_header(vector.wire)?;
    if vector.wire.len() != 20 {
        return Err(Failure::InvalidEnvelope);
    }
    if !matches!(vector.value, Value::HotlineHeader(expected) if header == expected) {
        return Err(Failure::ContextMismatch);
    }
    Ok(())
}

fn validate_hotline_body_envelope(vector: &Vector, context: HotlineHeader) -> Result<(), Failure> {
    let header_bytes = vector.wire.get(..20).ok_or(Failure::Truncated)?;
    let header = read_hotline_header(header_bytes)?;
    if header != context {
        return Err(Failure::ContextMismatch);
    }

    let frame_data = vector
        .wire
        .len()
        .checked_sub(20)
        .ok_or(Failure::InvalidEnvelope)?;
    if usize::try_from(header.data_size).map_err(|_| Failure::InvalidLength)? != frame_data {
        return Err(Failure::InvalidEnvelope);
    }
    if header.total_size < header.data_size {
        return Err(Failure::InvalidEnvelope);
    }
    if usize::try_from(header.total_size).map_err(|_| Failure::InvalidLength)? > MAX_PARAMETER_BYTES
    {
        return Err(Failure::InvalidEnvelope);
    }
    Ok(())
}

fn validate_modbus_envelope(
    vector: &Vector,
    transaction_id: u16,
    unit_id: u8,
) -> Result<(), Failure> {
    let header_bytes = vector.wire.get(..7).ok_or(Failure::Truncated)?;
    let mut cursor = Cursor::new(header_bytes);
    let header = MbapHeaderLayout::read(&mut cursor)?;
    cursor.finish()?;
    let expected_length = vector
        .wire
        .len()
        .checked_sub(6)
        .ok_or(Failure::InvalidEnvelope)?;
    let expected_context = (0, transaction_id, unit_id, expected_length);
    let actual_context = (
        header.protocol_id,
        header.transaction_id,
        header.unit_id,
        usize::from(header.length),
    );
    if actual_context != expected_context || !(2..=254).contains(&header.length) {
        return Err(Failure::ContextMismatch);
    }
    Ok(())
}
