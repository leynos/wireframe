//! Private Deku layouts and bounded adapters for the independent protocol vectors.

mod layout;
mod limits;
#[cfg(test)]
mod tests;

use layout::{
    ExceptionLayout,
    HeaderLayout,
    ParameterListLayout,
    ReadRequestLayout,
    ReadResponseLayout,
    TaggedFieldLayout,
    append,
    read,
};
use limits::{
    BoundedSink,
    Budgets,
    NativeError,
    Resource,
    check,
    preflight_field,
    preflight_parameters,
    preflight_registers,
};

use crate::vectors::{Context, Field, HotlineHeader, Value, Vector};

const HOTLINE_HEADER_BYTES: usize = 20;

#[derive(Debug, Eq, PartialEq)]
struct DecodeReport<'a> {
    pub value: NativeValue,
    pub consumed_bits: usize,
    pub remaining_bytes: &'a [u8],
    pub remaining_bits: Vec<bool>,
    pub bit_offset: u8,
}

impl DecodeReport<'_> {
    pub fn is_exact_for(&self, input_bytes: usize) -> bool {
        self.consumed_bits == input_bytes.saturating_mul(8)
            && self.remaining_bytes.is_empty()
            && self.remaining_bits.is_empty()
            && self.bit_offset == 0
    }
}

#[derive(Debug, Eq, PartialEq)]
enum NativeValue {
    HotlineHeader(HotlineHeader),
    HotlineTaggedField {
        tag: u16,
        value: Vec<u8>,
    },
    HotlineParameters {
        fields: Vec<OwnedField>,
    },
    ModbusReadRequest {
        function: u8,
        start_address: u16,
        quantity: u16,
    },
    ModbusReadResponse {
        function: u8,
        registers: Vec<u16>,
    },
    ModbusException {
        function: u8,
        exception_code: u8,
    },
}

#[derive(Debug, Eq, PartialEq)]
struct OwnedField {
    pub tag: u16,
    pub value: Vec<u8>,
}

fn decode(vector: &Vector, budgets: Budgets) -> Result<DecodeReport<'_>, NativeError> {
    let input = vector
        .wire
        .get(vector.body_range.clone())
        .ok_or(NativeError::InvalidRange)?;
    check(Resource::InputBytes, input.len(), budgets.max_input_bytes)?;
    let parsed = match &vector.value {
        Value::HotlineHeader(_) => {
            let result = read::<HeaderLayout, ()>(input, (), budgets.max_input_bytes)?;
            map_report(result, |layout| {
                HotlineHeader::try_from(layout).map(NativeValue::HotlineHeader)
            })?
        }
        Value::HotlineTaggedField { .. } => decode_field(vector, input, budgets)?,
        Value::HotlineParameters { .. } => decode_parameters(vector, input, budgets)?,
        Value::ModbusReadRequest { .. } => {
            validate_modbus_context(vector)?;
            let result = read::<ReadRequestLayout, ()>(input, (), budgets.max_input_bytes)?;
            map_report(result, |request| {
                Ok(NativeValue::ModbusReadRequest {
                    function: request.function,
                    start_address: request.start_address,
                    quantity: request.quantity,
                })
            })?
        }
        Value::ModbusReadResponse { .. } => {
            validate_modbus_context(vector)?;
            preflight_registers(input, budgets)?;
            let result = read::<ReadResponseLayout, ()>(input, (), budgets.max_input_bytes)?;
            map_report(result, |response| {
                Ok(NativeValue::ModbusReadResponse {
                    function: response.function,
                    registers: response.registers,
                })
            })?
        }
        Value::ModbusException { .. } => {
            validate_modbus_context(vector)?;
            let result = read::<ExceptionLayout, ()>(input, (), budgets.max_input_bytes)?;
            map_report(result, |exception| {
                Ok(NativeValue::ModbusException {
                    function: exception.function,
                    exception_code: exception.exception_code,
                })
            })?
        }
    };
    Ok(parsed)
}

fn encode(vector: &Vector, budgets: Budgets) -> Result<Vec<u8>, NativeError> {
    let mut sink = BoundedSink::new(budgets.max_output_bytes);
    match &vector.value {
        Value::HotlineHeader(header) => {
            append(&mut sink, &HeaderLayout::from(*header), ())?;
        }
        Value::HotlineTaggedField { tag, value } => {
            let field = make_field(vector, *tag, value, budgets)?;
            append(&mut sink, &field, ())?;
        }
        Value::HotlineParameters { fields } => {
            let header = hotline_context(vector)?;
            validate_hotline_context(vector)?;
            let params = make_parameters(fields, header, budgets)?;
            append(&mut sink, &params, ())?;
        }
        Value::ModbusReadRequest {
            function,
            start_address,
            quantity,
        } => {
            validate_modbus_context(vector)?;
            check(Resource::OutputBytes, 5, budgets.max_output_bytes)?;
            let body = ReadRequestLayout {
                function: *function,
                start_address: *start_address,
                quantity: *quantity,
            };
            append(&mut sink, &body, ())?;
        }
        Value::ModbusReadResponse {
            function,
            registers,
        } => {
            let response = make_response(vector, *function, registers, budgets)?;
            append(&mut sink, &response, ())?;
        }
        Value::ModbusException {
            function,
            exception_code,
        } => {
            validate_modbus_context(vector)?;
            check(Resource::OutputBytes, 2, budgets.max_output_bytes)?;
            append(
                &mut sink,
                &ExceptionLayout {
                    function: *function,
                    exception_code: *exception_code,
                },
                (),
            )?;
        }
    }
    Ok(sink.into_bytes())
}

fn map_report<T>(
    report: layout::Report<'_, T>,
    map: impl FnOnce(T) -> Result<NativeValue, NativeError>,
) -> Result<DecodeReport<'_>, NativeError> {
    Ok(DecodeReport {
        value: map(report.value)?,
        consumed_bits: report.consumed_bits,
        remaining_bytes: report.remaining,
        remaining_bits: report.remaining_bits,
        bit_offset: report.bit_offset,
    })
}

fn hotline_context(vector: &Vector) -> Result<HotlineHeader, NativeError> {
    match vector.context {
        Context::Hotline(header) => Ok(header),
        _ => Err(NativeError::WrongContext),
    }
}

fn validate_hotline_context(vector: &Vector) -> Result<(), NativeError> {
    let context = hotline_context(vector)?;
    if vector.wire.len() < HOTLINE_HEADER_BYTES {
        return Err(NativeError::WrongContext);
    }
    let parsed = read::<HeaderLayout, ()>(
        &vector.wire[..HOTLINE_HEADER_BYTES],
        (),
        HOTLINE_HEADER_BYTES,
    )?;
    if HotlineHeader::try_from(parsed.value)? != context {
        return Err(NativeError::WrongContext);
    }
    Ok(())
}

fn validate_modbus_context(vector: &Vector) -> Result<(), NativeError> {
    let Context::Modbus {
        transaction_id,
        unit_id,
    } = vector.context
    else {
        return Err(NativeError::WrongContext);
    };
    let [hi, lo, 0, 0, len_hi, len_lo, unit, ..] = vector.wire else {
        return Err(NativeError::WrongContext);
    };
    let declared = usize::from(u16::from_be_bytes([*len_hi, *len_lo]));
    if declared != vector.wire.len() - 6 {
        return Err(NativeError::WrongContext);
    }
    if u16::from_be_bytes([*hi, *lo]) != transaction_id || *unit != unit_id {
        return Err(NativeError::WrongContext);
    }
    Ok(())
}

fn make_parameters(
    fields: &[Field<'_>],
    header: HotlineHeader,
    budgets: Budgets,
) -> Result<ParameterListLayout, NativeError> {
    check(
        Resource::FieldCount,
        fields.len(),
        budgets.max_fields.min(usize::from(u16::MAX)),
    )?;
    let total_limit = budgets
        .max_total_bytes
        .min(usize::try_from(header.total_size).unwrap_or(usize::MAX))
        .min(usize::try_from(header.data_size).unwrap_or(usize::MAX));
    let mut body_bytes = 2usize;
    check(Resource::TotalBytes, body_bytes, total_limit)?;
    check(Resource::OutputBytes, body_bytes, budgets.max_output_bytes)?;
    for field in fields {
        check(
            Resource::FieldBytes,
            field.value.len(),
            budgets.max_field_bytes,
        )?;
        u16::try_from(field.value.len()).map_err(|_| NativeError::Limit {
            resource: Resource::FieldBytes,
            requested: field.value.len(),
            limit: usize::from(u16::MAX),
        })?;
        body_bytes = body_bytes
            .checked_add(4 + field.value.len())
            .ok_or(NativeError::InvalidRange)?;
        check(Resource::TotalBytes, body_bytes, total_limit)?;
        check(Resource::OutputBytes, body_bytes, budgets.max_output_bytes)?;
    }
    if body_bytes != usize::try_from(header.data_size).unwrap_or(usize::MAX) {
        return Err(NativeError::WrongContext);
    }
    check(Resource::InputBytes, body_bytes, budgets.max_input_bytes)?;
    let encoded = fields
        .iter()
        .map(|field| TaggedFieldLayout::new(field.tag, field.value.to_vec()))
        .collect::<Result<Vec<_>, _>>()?;
    ParameterListLayout::new(encoded)
}

fn decode_field<'a>(
    vector: &Vector,
    input: &'a [u8],
    budgets: Budgets,
) -> Result<DecodeReport<'a>, NativeError> {
    let header = hotline_context(vector)?;
    validate_hotline_context(vector)?;
    let field_bytes = preflight_field(input, budgets)?;
    if field_bytes.saturating_add(2) > usize::try_from(header.data_size).unwrap_or(usize::MAX) {
        return Err(NativeError::WrongContext);
    }
    let result = read::<TaggedFieldLayout, ()>(input, (), budgets.max_input_bytes)?;
    map_report(result, |field| {
        Ok(NativeValue::HotlineTaggedField {
            tag: field.tag,
            value: field.value,
        })
    })
}

fn decode_parameters<'a>(
    vector: &Vector,
    input: &'a [u8],
    budgets: Budgets,
) -> Result<DecodeReport<'a>, NativeError> {
    let header = hotline_context(vector)?;
    validate_hotline_context(vector)?;
    preflight_parameters(input, header, budgets)?;
    let result = read::<ParameterListLayout, ()>(input, (), budgets.max_input_bytes)?;
    map_report(result, |parameters| {
        let fields = parameters
            .fields
            .into_iter()
            .map(|field| OwnedField {
                tag: field.tag,
                value: field.value,
            })
            .collect();
        Ok(NativeValue::HotlineParameters { fields })
    })
}

fn make_field(
    vector: &Vector,
    tag: u16,
    value: &[u8],
    budgets: Budgets,
) -> Result<TaggedFieldLayout, NativeError> {
    let header = hotline_context(vector)?;
    validate_hotline_context(vector)?;
    check(Resource::FieldBytes, value.len(), budgets.max_field_bytes)?;
    check(
        Resource::OutputBytes,
        value.len().saturating_add(4),
        budgets.max_output_bytes,
    )?;
    if value.len().saturating_add(6) != usize::try_from(header.data_size).unwrap_or(usize::MAX) {
        return Err(NativeError::WrongContext);
    }
    u16::try_from(value.len()).map_err(|_| NativeError::Limit {
        resource: Resource::FieldBytes,
        requested: value.len(),
        limit: usize::from(u16::MAX),
    })?;
    TaggedFieldLayout::new(tag, value.to_vec())
}

fn make_response(
    vector: &Vector,
    function: u8,
    registers: &[u16],
    budgets: Budgets,
) -> Result<ReadResponseLayout, NativeError> {
    validate_modbus_context(vector)?;
    check(
        Resource::RegisterCount,
        registers.len(),
        budgets.max_registers,
    )?;
    let byte_count = registers
        .len()
        .checked_mul(2)
        .ok_or(NativeError::InvalidRange)?;
    check(
        Resource::OutputBytes,
        byte_count.saturating_add(2),
        budgets.max_output_bytes,
    )?;
    ReadResponseLayout::new(function, registers)
}
