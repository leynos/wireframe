//! Macro-generated reader and writer used as a small comparison control.

use self::{
    envelope::{read_hotline_header, validate_envelope},
    fragments::verify_fragments,
    layout::{Cursor, ModbusExceptionLayout, ModbusReadRequestLayout},
    matching::matches_expected,
    writer::encode_wire,
};
use super::{Context, Field, HotlineHeader, VECTOR_CASES, Value, Vector};

mod envelope;
mod fragments;
mod layout;
mod matching;
mod mixed;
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
