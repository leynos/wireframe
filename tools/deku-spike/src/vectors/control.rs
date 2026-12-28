//! Macro-generated reader and writer used as a small comparison control.

use self::{
    layout::{
        Cursor,
        HotlineHeaderLayout,
        MbapHeaderLayout,
        ModbusExceptionLayout,
        ModbusReadRequestLayout,
    },
    writer::encode_wire,
};
use super::{Context, Field, HotlineHeader, Protocol, VECTOR_CASES, Value, Vector};

mod layout;
mod writer;

const MAX_PARAMETER_BYTES: usize = 64 * 1024;

/// A malformed input or a mismatch in the independent vector contract.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Failure {
    /// The input ended before a declared field was available.
    Truncated,
    /// A declaration left bytes unread.
    TrailingBytes,
    /// A field length or count cannot fit the input or wire format.
    InvalidLength,
    /// A native header or MBAP envelope was invalid.
    InvalidEnvelope,
    /// The external context did not match the native envelope.
    ContextMismatch,
    /// Decoded fields differed from the independent expected value.
    ValueMismatch,
    /// Encoded layout bytes differed from the independent wire slice.
    EncodeMismatch,
    /// Fragment frame payloads did not reassemble to the canonical body.
    FragmentMismatch,
    /// The vector described an unsupported protocol and layout combination.
    UnsupportedLayout,
}

/// Decoded values emitted by the generated reader control.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Decoded<'a> {
    /// Parsed twenty-byte Hotline header.
    HotlineHeader(HotlineHeader),
    /// Parsed individual Hotline field.
    HotlineTaggedField(Field<'a>),
    /// Parsed counted Hotline parameter stream.
    HotlineParameters(Vec<Field<'a>>),
    /// Parsed function 03 request body.
    ModbusReadRequest {
        function: u8,
        start_address: u16,
        quantity: u16,
    },
    /// Parsed successful function 03 response body.
    ModbusReadResponse { function: u8, registers: Vec<u16> },
    /// Parsed Modbus exception response body.
    ModbusException { function: u8, exception_code: u8 },
}

fn read_hotline_header(input: &[u8]) -> Result<HotlineHeader, Failure> {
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

fn read_field<'a>(cursor: &mut Cursor<'a>) -> Result<Field<'a>, Failure> {
    let tag = cursor.read::<u16>()?;
    let length = usize::from(cursor.read::<u16>()?);
    let value = cursor.take(length)?;
    Ok(Field { tag, value })
}

fn read_parameters(input: &[u8]) -> Result<Vec<Field<'_>>, Failure> {
    let mut cursor = Cursor::new(input);
    let count = usize::from(cursor.read::<u16>()?);
    if count > cursor.remaining() / 4 {
        return Err(Failure::InvalidLength);
    }
    let mut fields = Vec::with_capacity(count);
    for _ in 0..count {
        fields.push(read_field(&mut cursor)?);
    }
    cursor.finish()?;
    Ok(fields)
}

fn validate_envelope(vector: &Vector) -> Result<(), Failure> {
    match (vector.protocol, vector.context) {
        (Protocol::Hotline, Context::None) => {
            let header = read_hotline_header(vector.wire)?;
            if vector.wire.len() != 20 {
                return Err(Failure::InvalidEnvelope);
            }
            if !matches!(vector.value, Value::HotlineHeader(expected) if header == expected) {
                return Err(Failure::ContextMismatch);
            }
        }
        (Protocol::Hotline, Context::Hotline(context)) => {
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
            if usize::try_from(header.data_size).map_err(|_| Failure::InvalidLength)? != frame_data
                || header.total_size < header.data_size
                || usize::try_from(header.total_size).map_err(|_| Failure::InvalidLength)?
                    > MAX_PARAMETER_BYTES
            {
                return Err(Failure::InvalidEnvelope);
            }
        }
        (
            Protocol::ModbusTcp,
            Context::Modbus {
                transaction_id,
                unit_id,
            },
        ) => {
            let header_bytes = vector.wire.get(..7).ok_or(Failure::Truncated)?;
            let mut cursor = Cursor::new(header_bytes);
            let header = MbapHeaderLayout::read(&mut cursor)?;
            cursor.finish()?;
            let expected_length = vector
                .wire
                .len()
                .checked_sub(6)
                .ok_or(Failure::InvalidEnvelope)?;
            if header.protocol_id != 0
                || header.transaction_id != transaction_id
                || header.unit_id != unit_id
                || usize::from(header.length) != expected_length
                || !(2..=254).contains(&header.length)
            {
                return Err(Failure::ContextMismatch);
            }
        }
        _ => return Err(Failure::UnsupportedLayout),
    }
    Ok(())
}

fn decode_body<'a>(vector: &Vector, body: &'a [u8]) -> Result<Decoded<'a>, Failure> {
    let mut cursor = Cursor::new(body);
    let decoded = match vector.value {
        Value::HotlineHeader(_) => Decoded::HotlineHeader(read_hotline_header(body)?),
        Value::HotlineTaggedField { .. } => {
            let field = read_field(&mut cursor)?;
            cursor.finish()?;
            Decoded::HotlineTaggedField(field)
        }
        Value::HotlineParameters { .. } => Decoded::HotlineParameters(read_parameters(body)?),
        Value::ModbusReadRequest { .. } => {
            let layout = ModbusReadRequestLayout::read(&mut cursor)?;
            cursor.finish()?;
            Decoded::ModbusReadRequest {
                function: layout.function,
                start_address: layout.start_address,
                quantity: layout.quantity,
            }
        }
        Value::ModbusReadResponse { .. } => {
            let function = cursor.read::<u8>()?;
            let byte_count = usize::from(cursor.read::<u8>()?);
            if !byte_count.is_multiple_of(2) || byte_count != cursor.remaining() {
                return Err(Failure::InvalidLength);
            }
            let mut registers = Vec::with_capacity(byte_count / 2);
            for _ in 0..byte_count / 2 {
                registers.push(cursor.read::<u16>()?);
            }
            cursor.finish()?;
            Decoded::ModbusReadResponse {
                function,
                registers,
            }
        }
        Value::ModbusException { .. } => {
            let layout = ModbusExceptionLayout::read(&mut cursor)?;
            cursor.finish()?;
            Decoded::ModbusException {
                function: layout.function,
                exception_code: layout.exception_code,
            }
        }
    };
    Ok(decoded)
}

fn matches_expected(expected: Value<'_>, decoded: &Decoded<'_>) -> bool {
    match (expected, decoded) {
        (Value::HotlineHeader(expected), Decoded::HotlineHeader(actual)) => expected == *actual,
        (Value::HotlineTaggedField { tag, value }, Decoded::HotlineTaggedField(actual)) => {
            tag == actual.tag && value == actual.value
        }
        (Value::HotlineParameters { fields }, Decoded::HotlineParameters(actual)) => {
            fields == actual.as_slice()
        }
        (
            Value::ModbusReadRequest {
                function,
                start_address,
                quantity,
            },
            Decoded::ModbusReadRequest {
                function: actual_function,
                start_address: actual_start,
                quantity: actual_quantity,
            },
        ) => {
            function == *actual_function
                && start_address == *actual_start
                && quantity == *actual_quantity
        }
        (
            Value::ModbusReadResponse {
                function,
                registers,
            },
            Decoded::ModbusReadResponse {
                function: actual_function,
                registers: actual_registers,
            },
        ) => function == *actual_function && registers == actual_registers.as_slice(),
        (
            Value::ModbusException {
                function,
                exception_code,
            },
            Decoded::ModbusException {
                function: actual_function,
                exception_code: actual_exception,
            },
        ) => function == *actual_function && exception_code == *actual_exception,
        _ => false,
    }
}

fn verify_fragments(vector: &Vector, body: &[u8]) -> Result<(), Failure> {
    let Some(frames) = vector.fragment_frames else {
        return Ok(());
    };
    let Context::Hotline(context) = vector.context else {
        return Err(Failure::UnsupportedLayout);
    };
    let expected_total = usize::try_from(context.total_size).map_err(|_| Failure::InvalidLength)?;
    let mut assembled = Vec::new();
    for frame in frames {
        let header_bytes = frame.get(..20).ok_or(Failure::Truncated)?;
        let header = read_hotline_header(header_bytes)?;
        let data = frame.get(20..).ok_or(Failure::Truncated)?;
        if header.flags != context.flags
            || header.is_reply != context.is_reply
            || header.transaction_type != context.transaction_type
            || header.transaction_id != context.transaction_id
            || header.error_code != context.error_code
            || header.total_size != context.total_size
            || usize::try_from(header.data_size).map_err(|_| Failure::InvalidLength)? != data.len()
        {
            return Err(Failure::FragmentMismatch);
        }
        let next_length = assembled
            .len()
            .checked_add(data.len())
            .ok_or(Failure::InvalidLength)?;
        if next_length > MAX_PARAMETER_BYTES || next_length > expected_total {
            return Err(Failure::InvalidLength);
        }
        assembled.extend_from_slice(data);
    }
    if assembled.as_slice() != body || assembled.len() != expected_total {
        return Err(Failure::FragmentMismatch);
    }
    Ok(())
}

/// Verify every vector against this generated reader and writer control.
pub(crate) fn verify_all() -> Result<(), CaseFailure> {
    for vector in VECTOR_CASES {
        verify(vector).map_err(|reason| CaseFailure {
            case: vector.name,
            reason,
        })?;
    }
    Ok(())
}

/// The vector name and reason when a generated control check fails.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CaseFailure {
    /// Vector case that failed.
    pub case: &'static str,
    /// Failure reported by the reader or writer control.
    pub reason: Failure,
}

fn verify(vector: &Vector) -> Result<(), Failure> {
    validate_envelope(vector)?;
    let body = vector
        .wire
        .get(vector.body_range.clone())
        .ok_or(Failure::InvalidLength)?;
    let decoded = decode_body(vector, body)?;
    if !matches_expected(vector.value, &decoded) {
        return Err(Failure::ValueMismatch);
    }
    if encode_wire(vector)?.as_slice() != vector.wire {
        return Err(Failure::EncodeMismatch);
    }
    verify_fragments(vector, body)
}

#[cfg(test)]
mod tests {
    use super::verify_all;

    #[test]
    fn generated_reader_and_writer_match_every_vector() {
        assert_eq!(verify_all(), Ok(()));
    }
}
