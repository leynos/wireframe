//! `bin-proto` declarations used by the shared native fixture comparison.

use bin_proto::{BigEndian, BitDecode, BitDecodeExt, BitEncode, BitEncodeExt};

use super::{Observed, ObservedField, body, expected_modbus_context};
use crate::vectors::{HotlineHeader, Value, Vector};

#[derive(BitDecode, BitEncode, Debug)]
struct HeaderLayout {
    flags: u8,
    reply_marker: u8,
    transaction_type: u16,
    transaction_id: u32,
    error_code: u32,
    total_size: u32,
    data_size: u32,
}

#[derive(BitDecode, BitEncode, Debug)]
#[bin_proto(ctx = HotlineHeader)]
struct FieldLayout {
    tag: u16,
    #[bin_proto(tag_type = u16, tag_value = value.len() as u16)]
    #[bin_proto(assert = value.len() + 4 <= __ctx.data_size as usize)]
    value: Vec<u8>,
}

#[derive(BitDecode, BitEncode, Debug)]
#[bin_proto(ctx = HotlineHeader)]
struct ParametersLayout {
    #[bin_proto(tag_type = u16, tag_value = fields.len() as u16)]
    fields: Vec<FieldLayout>,
}

#[derive(Clone, Copy)]
struct ModbusContext {
    _transaction_id: u16,
    _unit_id: u8,
}

#[derive(BitDecode, BitEncode, Debug)]
#[bin_proto(ctx = ModbusContext)]
struct ReadRequestLayout {
    function: u8,
    start_address: u16,
    quantity: u16,
}

#[derive(BitDecode, BitEncode, Debug)]
#[bin_proto(ctx = ModbusContext)]
struct ReadResponseLayout {
    function: u8,
    #[bin_proto(write_value = (registers.len() * 2) as u8)]
    byte_count: u8,
    #[bin_proto(assert = byte_count.is_multiple_of(2))]
    #[bin_proto(tag = (*byte_count / 2) as usize)]
    registers: Vec<u16>,
}

#[derive(BitDecode, BitEncode, Debug)]
#[bin_proto(ctx = ModbusContext)]
struct ExceptionLayout {
    function: u8,
    exception_code: u8,
}

fn header_from_layout(layout: HeaderLayout) -> Result<HotlineHeader, String> {
    let is_reply = match layout.reply_marker {
        0 => false,
        1 => true,
        other => return Err(format!("invalid Hotline reply marker {other}")),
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

fn header_to_layout(header: HotlineHeader) -> HeaderLayout {
    HeaderLayout {
        flags: header.flags,
        reply_marker: u8::from(header.is_reply),
        transaction_type: header.transaction_type,
        transaction_id: header.transaction_id,
        error_code: header.error_code,
        total_size: header.total_size,
        data_size: header.data_size,
    }
}

fn hotline_context(vector: &Vector) -> Result<HotlineHeader, String> {
    match vector.context {
        crate::vectors::Context::Hotline(header) => Ok(header),
        _ => Err(format!("{} has no Hotline layout context", vector.name)),
    }
}

fn modbus_context(vector: &Vector) -> Result<ModbusContext, String> {
    let (transaction_id, unit_id) = expected_modbus_context(vector)?;
    Ok(ModbusContext {
        _transaction_id: transaction_id,
        _unit_id: unit_id,
    })
}

pub(super) fn decode(vector: &Vector) -> Result<Observed, String> {
    let bytes = body(vector);
    match vector.value {
        Value::HotlineHeader(_) => {
            let layout = HeaderLayout::decode_all_bytes::<BigEndian>(bytes)
                .map_err(|error| error.to_string())?;
            Ok(Observed::HotlineHeader(header_from_layout(layout)?))
        }
        Value::HotlineTaggedField { .. } => {
            let mut context = hotline_context(vector)?;
            let layout =
                FieldLayout::decode_all_bytes_ctx::<BigEndian, _, _>(bytes, &mut context, ())
                    .map_err(|error| error.to_string())?;
            Ok(Observed::HotlineTaggedField {
                tag: layout.tag,
                value: layout.value,
            })
        }
        Value::HotlineParameters { .. } => {
            let mut context = hotline_context(vector)?;
            let layout =
                ParametersLayout::decode_all_bytes_ctx::<BigEndian, _, _>(bytes, &mut context, ())
                    .map_err(|error| error.to_string())?;
            Ok(Observed::HotlineParameters(
                layout
                    .fields
                    .into_iter()
                    .map(|field| ObservedField {
                        tag: field.tag,
                        value: field.value,
                    })
                    .collect(),
            ))
        }
        Value::ModbusReadRequest { .. } => {
            let mut context = modbus_context(vector)?;
            let layout =
                ReadRequestLayout::decode_all_bytes_ctx::<BigEndian, _, _>(bytes, &mut context, ())
                    .map_err(|error| error.to_string())?;
            Ok(Observed::ModbusReadRequest {
                function: layout.function,
                start_address: layout.start_address,
                quantity: layout.quantity,
            })
        }
        Value::ModbusReadResponse { .. } => {
            let mut context = modbus_context(vector)?;
            let layout = ReadResponseLayout::decode_all_bytes_ctx::<BigEndian, _, _>(
                bytes,
                &mut context,
                (),
            )
            .map_err(|error| error.to_string())?;
            Ok(Observed::ModbusReadResponse {
                function: layout.function,
                registers: layout.registers,
            })
        }
        Value::ModbusException { .. } => {
            let mut context = modbus_context(vector)?;
            let layout =
                ExceptionLayout::decode_all_bytes_ctx::<BigEndian, _, _>(bytes, &mut context, ())
                    .map_err(|error| error.to_string())?;
            Ok(Observed::ModbusException {
                function: layout.function,
                exception_code: layout.exception_code,
            })
        }
    }
}

pub(super) fn encode(vector: &Vector) -> Result<Vec<u8>, String> {
    match vector.value {
        Value::HotlineHeader(header) => header_to_layout(header)
            .encode_bytes::<BigEndian>()
            .map_err(|error| error.to_string()),
        Value::HotlineTaggedField { tag, value } => {
            let mut context = hotline_context(vector)?;
            FieldLayout {
                tag,
                value: value.to_vec(),
            }
            .encode_bytes_ctx::<BigEndian, _, _>(&mut context, ())
            .map_err(|error| error.to_string())
        }
        Value::HotlineParameters { fields } => {
            let mut context = hotline_context(vector)?;
            ParametersLayout {
                fields: fields
                    .iter()
                    .map(|field| FieldLayout {
                        tag: field.tag,
                        value: field.value.to_vec(),
                    })
                    .collect(),
            }
            .encode_bytes_ctx::<BigEndian, _, _>(&mut context, ())
            .map_err(|error| error.to_string())
        }
        Value::ModbusReadRequest {
            function,
            start_address,
            quantity,
        } => ReadRequestLayout {
            function,
            start_address,
            quantity,
        }
        .encode_bytes_ctx::<BigEndian, _, _>(&mut modbus_context(vector)?, ())
        .map_err(|error| error.to_string()),
        Value::ModbusReadResponse {
            function,
            registers,
        } => ReadResponseLayout {
            function,
            byte_count: (registers.len() * 2) as u8,
            registers: registers.to_vec(),
        }
        .encode_bytes_ctx::<BigEndian, _, _>(&mut modbus_context(vector)?, ())
        .map_err(|error| error.to_string()),
        Value::ModbusException {
            function,
            exception_code,
        } => ExceptionLayout {
            function,
            exception_code,
        }
        .encode_bytes_ctx::<BigEndian, _, _>(&mut modbus_context(vector)?, ())
        .map_err(|error| error.to_string()),
    }
}
