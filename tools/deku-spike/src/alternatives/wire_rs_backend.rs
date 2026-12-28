//! `wire-rs` slice reader and writer used by the shared fixture comparison.

use wire_rs::{WireReader, WireWriter};

use super::{Observed, ObservedField, body};
use crate::vectors::{Context, HotlineHeader, VECTOR_CASES, Value, Vector};

fn read<T>(reader: &mut WireReader<'_, true>, name: &str) -> Result<T, String>
where
    T: wire_rs::WireRead,
{
    reader.read().map_err(|error| format!("{name}: {error:?}"))
}

fn write<T>(writer: &mut WireWriter<'_, true>, value: &T, name: &str) -> Result<(), String>
where
    T: wire_rs::WireWrite + ?Sized,
{
    writer
        .write(value)
        .map_err(|error| format!("{name}: {error:?}"))
}

fn decode_header(bytes: &[u8], name: &str) -> Result<HotlineHeader, String> {
    let mut reader = WireReader::<true>::new(bytes);
    let flags: u8 = read(&mut reader, name)?;
    let reply_marker: u8 = read(&mut reader, name)?;
    let transaction_type: u16 = read(&mut reader, name)?;
    let transaction_id: u32 = read(&mut reader, name)?;
    let error_code: u32 = read(&mut reader, name)?;
    let total_size: u32 = read(&mut reader, name)?;
    let data_size: u32 = read(&mut reader, name)?;
    reader
        .finalize()
        .map_err(|error| format!("{name}: {error:?}"))?;
    let is_reply = match reply_marker {
        0 => false,
        1 => true,
        other => return Err(format!("{name}: invalid Hotline reply marker {other}")),
    };
    Ok(HotlineHeader {
        flags,
        is_reply,
        transaction_type,
        transaction_id,
        error_code,
        total_size,
        data_size,
    })
}

fn check_wire_context(vector: &Vector) -> Result<(), String> {
    match vector.context {
        Context::None => Ok(()),
        Context::Hotline(expected) => {
            let actual = decode_header(&vector.wire[..20], vector.name)?;
            if actual == expected {
                Ok(())
            } else {
                Err(format!(
                    "{} Hotline context does not match wire",
                    vector.name
                ))
            }
        }
        Context::Modbus {
            transaction_id,
            unit_id,
        } => {
            let mut reader = WireReader::<true>::new(vector.wire);
            let actual_transaction_id = read::<u16>(&mut reader, vector.name)?;
            let protocol_id = read::<u16>(&mut reader, vector.name)?;
            let length = read::<u16>(&mut reader, vector.name)?;
            let actual_unit_id = read::<u8>(&mut reader, vector.name)?;
            if actual_transaction_id != transaction_id
                || protocol_id != 0
                || usize::from(length) + 6 != vector.wire.len()
                || actual_unit_id != unit_id
            {
                return Err(format!(
                    "{} Modbus context does not match wire",
                    vector.name
                ));
            }
            Ok(())
        }
    }
}

fn read_field(reader: &mut WireReader<'_, true>, name: &str) -> Result<ObservedField, String> {
    let tag = read(reader, name)?;
    let length = read::<u16>(reader, name)?;
    let value: &[u8] = reader
        .read_ref(usize::from(length))
        .map_err(|error| format!("{name}: {error:?}"))?;
    Ok(ObservedField {
        tag,
        value: value.to_vec(),
    })
}

pub(super) fn decode(vector: &Vector) -> Result<Observed, String> {
    check_wire_context(vector)?;
    let bytes = body(vector);
    let mut reader = WireReader::<true>::new(bytes);
    match vector.value {
        Value::HotlineHeader(_) => Ok(Observed::HotlineHeader(decode_header(bytes, vector.name)?)),
        Value::HotlineTaggedField { .. } => {
            let field = read_field(&mut reader, vector.name)?;
            reader
                .finalize()
                .map_err(|error| format!("{}: {error:?}", vector.name))?;
            Ok(Observed::HotlineTaggedField {
                tag: field.tag,
                value: field.value,
            })
        }
        Value::HotlineParameters { .. } => {
            let count = read::<u16>(&mut reader, vector.name)?;
            let mut fields = Vec::with_capacity(usize::from(count));
            for _ in 0..count {
                fields.push(read_field(&mut reader, vector.name)?);
            }
            reader
                .finalize()
                .map_err(|error| format!("{}: {error:?}", vector.name))?;
            Ok(Observed::HotlineParameters(fields))
        }
        Value::ModbusReadRequest { .. } => {
            let function = read(&mut reader, vector.name)?;
            let start_address = read(&mut reader, vector.name)?;
            let quantity = read(&mut reader, vector.name)?;
            reader
                .finalize()
                .map_err(|error| format!("{}: {error:?}", vector.name))?;
            Ok(Observed::ModbusReadRequest {
                function,
                start_address,
                quantity,
            })
        }
        Value::ModbusReadResponse { .. } => {
            let function = read(&mut reader, vector.name)?;
            let byte_count = read::<u8>(&mut reader, vector.name)?;
            if !byte_count.is_multiple_of(2) {
                return Err(format!("{} response byte count is odd", vector.name));
            }
            let mut registers = Vec::with_capacity(usize::from(byte_count / 2));
            for _ in 0..byte_count / 2 {
                registers.push(read(&mut reader, vector.name)?);
            }
            reader
                .finalize()
                .map_err(|error| format!("{}: {error:?}", vector.name))?;
            Ok(Observed::ModbusReadResponse {
                function,
                registers,
            })
        }
        Value::ModbusException { .. } => {
            let function = read(&mut reader, vector.name)?;
            let exception_code = read(&mut reader, vector.name)?;
            reader
                .finalize()
                .map_err(|error| format!("{}: {error:?}", vector.name))?;
            Ok(Observed::ModbusException {
                function,
                exception_code,
            })
        }
    }
}

fn output_buffer(vector: &Vector) -> Vec<u8> { vec![0; body(vector).len()] }

pub(super) fn encode(vector: &Vector) -> Result<Vec<u8>, String> {
    let mut bytes = output_buffer(vector);
    let mut writer = WireWriter::<true>::new(&mut bytes);
    match vector.value {
        Value::HotlineHeader(header) => {
            write(&mut writer, &header.flags, vector.name)?;
            write(&mut writer, &u8::from(header.is_reply), vector.name)?;
            write(&mut writer, &header.transaction_type, vector.name)?;
            write(&mut writer, &header.transaction_id, vector.name)?;
            write(&mut writer, &header.error_code, vector.name)?;
            write(&mut writer, &header.total_size, vector.name)?;
            write(&mut writer, &header.data_size, vector.name)?;
        }
        Value::HotlineTaggedField { tag, value } => {
            write(&mut writer, &tag, vector.name)?;
            let length = u16::try_from(value.len())
                .map_err(|error| format!("{} field length: {error}", vector.name))?;
            write(&mut writer, &length, vector.name)?;
            write(&mut writer, value, vector.name)?;
        }
        Value::HotlineParameters { fields } => {
            let count = u16::try_from(fields.len())
                .map_err(|error| format!("{} parameter count: {error}", vector.name))?;
            write(&mut writer, &count, vector.name)?;
            for field in fields {
                write(&mut writer, &field.tag, vector.name)?;
                let length = u16::try_from(field.value.len())
                    .map_err(|error| format!("{} field length: {error}", vector.name))?;
                write(&mut writer, &length, vector.name)?;
                write(&mut writer, field.value, vector.name)?;
            }
        }
        Value::ModbusReadRequest {
            function,
            start_address,
            quantity,
        } => {
            write(&mut writer, &function, vector.name)?;
            write(&mut writer, &start_address, vector.name)?;
            write(&mut writer, &quantity, vector.name)?;
        }
        Value::ModbusReadResponse {
            function,
            registers,
        } => {
            let byte_count = u8::try_from(registers.len() * 2)
                .map_err(|error| format!("{} response byte count: {error}", vector.name))?;
            write(&mut writer, &function, vector.name)?;
            write(&mut writer, &byte_count, vector.name)?;
            for register in registers {
                write(&mut writer, register, vector.name)?;
            }
        }
        Value::ModbusException {
            function,
            exception_code,
        } => {
            write(&mut writer, &function, vector.name)?;
            write(&mut writer, &exception_code, vector.name)?;
        }
    }
    // 0.2.1 checks the original slice length in finalize(). Probe the
    // remaining capacity instead. A failed advance leaves the cursor intact.
    if !matches!(
        writer.advance(1),
        Err(wire_rs::WireError::InsufficientBytes)
    ) {
        return Err(format!("{} did not fill its output", vector.name));
    }
    Ok(bytes)
}

#[test]
fn wire_rs_returns_a_borrowed_slice_for_a_contiguous_hotline_value() {
    let vector = VECTOR_CASES
        .iter()
        .find(|vector| matches!(vector.value, Value::HotlineTaggedField { .. }))
        .expect("tagged Hotline vector is present");
    let bytes = body(vector);
    let mut reader = WireReader::<true>::new(bytes);
    let _: u16 = reader.read().expect("field tag is readable");
    let length: u16 = reader.read().expect("field length is readable");
    let value: &[u8] = reader
        .read_ref(usize::from(length))
        .expect("field value borrows from the input");
    assert_eq!(value, &bytes[4..]);
    assert!(std::ptr::eq(value.as_ptr(), bytes[4..].as_ptr()));
}

#[test]
fn wire_writer_finalization_cannot_certify_a_full_nonempty_slice() {
    let mut buffer = [0; 1];
    let mut writer = WireWriter::<true>::new(&mut buffer);
    writer.write(&42u8).expect("one byte fits");
    assert!(matches!(
        writer.finalize(),
        Err(wire_rs::WireError::ExtraBytes)
    ));
    assert!(matches!(
        writer.advance(1),
        Err(wire_rs::WireError::InsufficientBytes)
    ));
    assert_eq!(buffer, [42]);
}
