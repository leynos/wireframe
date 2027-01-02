//! `binrw` declarations used by the shared native fixture comparison.

use binrw::{BinRead, BinReaderExt, BinWrite, BinWriterExt, io::Cursor};

use super::{Observed, ObservedField, body};
use crate::vectors::{HotlineHeader, Value, Vector};

#[binrw::binrw]
#[derive(Debug)]
#[brw(big)]
struct HeaderLayout {
    flags: u8,
    reply_marker: u8,
    transaction_type: u16,
    transaction_id: u32,
    error_code: u32,
    total_size: u32,
    data_size: u32,
}

#[binrw::binrw]
#[derive(Debug)]
#[brw(big)]
struct FieldLayout {
    tag: u16,
    #[br(temp)]
    #[bw(calc = value.len() as u16)]
    length: u16,
    #[br(count = length)]
    value: Vec<u8>,
}

#[binrw::binrw]
#[derive(Debug)]
#[brw(big)]
struct ParametersLayout {
    #[br(temp)]
    #[bw(calc = fields.len() as u16)]
    count: u16,
    #[br(count = count)]
    fields: Vec<FieldLayout>,
}

#[binrw::binrw]
#[derive(Debug)]
#[brw(big)]
struct ReadRequestLayout {
    function: u8,
    start_address: u16,
    quantity: u16,
}

#[binrw::binrw]
#[derive(Debug)]
#[brw(big)]
struct ReadResponseLayout {
    function: u8,
    #[br(temp)]
    #[bw(calc = (registers.len() * 2) as u8)]
    byte_count: u8,
    #[br(assert(byte_count.is_multiple_of(2)))]
    #[br(count = byte_count / 2)]
    registers: Vec<u16>,
}

#[binrw::binrw]
#[derive(Debug)]
#[brw(big)]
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

fn read_be<T>(bytes: &[u8], name: &str) -> Result<T, String>
where
    for<'a> T: BinRead<Args<'a> = ()>,
{
    let mut cursor = Cursor::new(bytes);
    let value = cursor
        .read_be::<T>()
        .map_err(|error| format!("{name}: {error}"))?;
    if cursor.position() != bytes.len() as u64 {
        return Err(format!(
            "{name} consumed {} of {} bytes",
            cursor.position(),
            bytes.len()
        ));
    }
    Ok(value)
}

fn write_be<T>(value: &T) -> Result<Vec<u8>, String>
where
    for<'a> T: BinWrite<Args<'a> = ()>,
{
    let mut cursor = Cursor::new(Vec::new());
    cursor.write_be(value).map_err(|error| error.to_string())?;
    Ok(cursor.into_inner())
}

pub(super) fn decode(vector: &Vector) -> Result<Observed, String> {
    let bytes = body(vector);
    match vector.value {
        Value::HotlineHeader(_) => {
            let layout = read_be::<HeaderLayout>(bytes, vector.name)?;
            Ok(Observed::HotlineHeader(header_from_layout(layout)?))
        }
        Value::HotlineTaggedField { .. } => {
            let layout = read_be::<FieldLayout>(bytes, vector.name)?;
            Ok(Observed::HotlineTaggedField {
                tag: layout.tag,
                value: layout.value,
            })
        }
        Value::HotlineParameters { .. } => {
            let layout = read_be::<ParametersLayout>(bytes, vector.name)?;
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
            let layout = read_be::<ReadRequestLayout>(bytes, vector.name)?;
            Ok(Observed::ModbusReadRequest {
                function: layout.function,
                start_address: layout.start_address,
                quantity: layout.quantity,
            })
        }
        Value::ModbusReadResponse { .. } => {
            let layout = read_be::<ReadResponseLayout>(bytes, vector.name)?;
            Ok(Observed::ModbusReadResponse {
                function: layout.function,
                registers: layout.registers,
            })
        }
        Value::ModbusException { .. } => {
            let layout = read_be::<ExceptionLayout>(bytes, vector.name)?;
            Ok(Observed::ModbusException {
                function: layout.function,
                exception_code: layout.exception_code,
            })
        }
    }
}

pub(super) fn encode(vector: &Vector) -> Result<Vec<u8>, String> {
    match vector.value {
        Value::HotlineHeader(header) => write_be(&header_to_layout(header)),
        Value::HotlineTaggedField { tag, value } => write_be(&FieldLayout {
            tag,
            value: value.to_vec(),
        }),
        Value::HotlineParameters { fields } => write_be(&ParametersLayout {
            fields: fields
                .iter()
                .map(|field| FieldLayout {
                    tag: field.tag,
                    value: field.value.to_vec(),
                })
                .collect(),
        }),
        Value::ModbusReadRequest {
            function,
            start_address,
            quantity,
        } => write_be(&ReadRequestLayout {
            function,
            start_address,
            quantity,
        }),
        Value::ModbusReadResponse {
            function,
            registers,
        } => write_be(&ReadResponseLayout {
            function,
            registers: registers.to_vec(),
        }),
        Value::ModbusException {
            function,
            exception_code,
        } => write_be(&ExceptionLayout {
            function,
            exception_code,
        }),
    }
}
