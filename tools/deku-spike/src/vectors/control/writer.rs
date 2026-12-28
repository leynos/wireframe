//! Writers for typed layout values and parameter field records.

use super::{
    Context,
    Failure,
    Field,
    HotlineHeader,
    Value,
    Vector,
    layout::{
        BigEndianInteger,
        HotlineHeaderLayout,
        MbapHeaderLayout,
        ModbusExceptionLayout,
        ModbusReadRequestLayout,
    },
};

fn write_hotline_header(header: HotlineHeader, output: &mut Vec<u8>) {
    HotlineHeaderLayout {
        flags: header.flags,
        reply_marker: u8::from(header.is_reply),
        transaction_type: header.transaction_type,
        transaction_id: header.transaction_id,
        error_code: header.error_code,
        total_size: header.total_size,
        data_size: header.data_size,
    }
    .write(output);
}

fn write_field(field: Field<'_>, output: &mut Vec<u8>) -> Result<(), Failure> {
    let length = u16::try_from(field.value.len()).map_err(|_| Failure::InvalidLength)?;
    field.tag.write_be(output);
    length.write_be(output);
    output.extend_from_slice(field.value);
    Ok(())
}

fn write_parameters(fields: &[Field<'_>], output: &mut Vec<u8>) -> Result<(), Failure> {
    let count = u16::try_from(fields.len()).map_err(|_| Failure::InvalidLength)?;
    count.write_be(output);
    for field in fields {
        write_field(*field, output)?;
    }
    Ok(())
}

pub(super) fn encode_value(value: Value<'_>) -> Result<Vec<u8>, Failure> {
    let mut output = Vec::new();
    match value {
        Value::HotlineHeader(header) => write_hotline_header(header, &mut output),
        Value::HotlineTaggedField { tag, value } => {
            write_field(Field { tag, value }, &mut output)?;
        }
        Value::HotlineParameters { fields } => write_parameters(fields, &mut output)?,
        Value::ModbusReadRequest {
            function,
            start_address,
            quantity,
        } => ModbusReadRequestLayout {
            function,
            start_address,
            quantity,
        }
        .write(&mut output),
        Value::ModbusReadResponse {
            function,
            registers,
        } => {
            let byte_count = registers
                .len()
                .checked_mul(2)
                .ok_or(Failure::InvalidLength)?;
            let byte_count = u8::try_from(byte_count).map_err(|_| Failure::InvalidLength)?;
            function.write_be(&mut output);
            byte_count.write_be(&mut output);
            for &register in registers {
                register.write_be(&mut output);
            }
        }
        Value::ModbusException {
            function,
            exception_code,
        } => ModbusExceptionLayout {
            function,
            exception_code,
        }
        .write(&mut output),
    }
    Ok(output)
}

pub(super) fn encode_wire(vector: &Vector) -> Result<Vec<u8>, Failure> {
    let body = encode_value(vector.value)?;
    let mut output = Vec::new();
    match vector.context {
        Context::None => {}
        Context::Hotline(header) => {
            write_hotline_header(header, &mut output);
            if matches!(vector.value, Value::HotlineTaggedField { .. }) {
                1_u16.write_be(&mut output);
            }
        }
        Context::Modbus {
            transaction_id,
            unit_id,
        } => {
            let length = u16::try_from(body.len() + 1).map_err(|_| Failure::InvalidLength)?;
            MbapHeaderLayout {
                transaction_id,
                protocol_id: 0,
                length,
                unit_id,
            }
            .write(&mut output);
        }
    }
    output.extend_from_slice(&body);
    Ok(output)
}
