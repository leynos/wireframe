//! Compare established binary layout crates against the native fixture corpus.

mod bin_proto_backend;
mod binrw_backend;
mod mixed;
mod rejection;
mod wire_rs_backend;

use super::vectors::{Context, HotlineHeader, VECTOR_CASES, Value, Vector};

#[derive(Debug, Eq, PartialEq)]
enum Observed {
    HotlineHeader(HotlineHeader),
    HotlineTaggedField {
        tag: u16,
        value: Vec<u8>,
    },
    HotlineParameters(Vec<ObservedField>),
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
struct ObservedField {
    tag: u16,
    value: Vec<u8>,
}

impl From<Value<'_>> for Observed {
    fn from(value: Value<'_>) -> Self {
        match value {
            Value::HotlineHeader(header) => Self::HotlineHeader(header),
            Value::HotlineTaggedField { tag, value } => Self::HotlineTaggedField {
                tag,
                value: value.to_vec(),
            },
            Value::HotlineParameters { fields } => Self::HotlineParameters(
                fields
                    .iter()
                    .map(|field| ObservedField {
                        tag: field.tag,
                        value: field.value.to_vec(),
                    })
                    .collect(),
            ),
            Value::ModbusReadRequest {
                function,
                start_address,
                quantity,
            } => Self::ModbusReadRequest {
                function,
                start_address,
                quantity,
            },
            Value::ModbusReadResponse {
                function,
                registers,
            } => Self::ModbusReadResponse {
                function,
                registers: registers.to_vec(),
            },
            Value::ModbusException {
                function,
                exception_code,
            } => Self::ModbusException {
                function,
                exception_code,
            },
        }
    }
}

fn body(vector: &Vector) -> &[u8] { &vector.wire[vector.body_range.clone()] }

fn expected_header(vector: &Vector) -> Result<Option<HotlineHeader>, String> {
    match vector.context {
        Context::None => Ok(None),
        Context::Hotline(header) => Ok(Some(header)),
        Context::Modbus { .. } => Err(format!(
            "{} has Modbus context for a Hotline operation",
            vector.name
        )),
    }
}

fn expected_modbus_context(vector: &Vector) -> Result<(u16, u8), String> {
    match vector.context {
        Context::Modbus {
            transaction_id,
            unit_id,
        } => Ok((transaction_id, unit_id)),
        _ => Err(format!(
            "{} does not have Modbus context for a Modbus operation",
            vector.name
        )),
    }
}

fn be_u16(bytes: &[u8]) -> Result<u16, String> {
    let pair: [u8; 2] = bytes
        .try_into()
        .map_err(|_| format!("expected two bytes, got {}", bytes.len()))?;
    Ok(u16::from_be_bytes(pair))
}

fn be_u32(bytes: &[u8]) -> Result<u32, String> {
    let word: [u8; 4] = bytes
        .try_into()
        .map_err(|_| format!("expected four bytes, got {}", bytes.len()))?;
    Ok(u32::from_be_bytes(word))
}

fn header_from_wire(bytes: &[u8]) -> Result<HotlineHeader, String> {
    if bytes.len() < 20 {
        return Err(format!("Hotline frame has {} header bytes", bytes.len()));
    }
    let reply_marker = bytes[1];
    let is_reply = match reply_marker {
        0 => false,
        1 => true,
        other => return Err(format!("invalid Hotline reply marker {other}")),
    };
    Ok(HotlineHeader {
        flags: bytes[0],
        is_reply,
        transaction_type: be_u16(&bytes[2..4])?,
        transaction_id: be_u32(&bytes[4..8])?,
        error_code: be_u32(&bytes[8..12])?,
        total_size: be_u32(&bytes[12..16])?,
        data_size: be_u32(&bytes[16..20])?,
    })
}

fn modbus_header_from_wire(bytes: &[u8]) -> Result<(u16, u16, u16, u8), String> {
    if bytes.len() < 7 {
        return Err(format!("Modbus TCP frame has {} header bytes", bytes.len()));
    }
    Ok((
        be_u16(&bytes[0..2])?,
        be_u16(&bytes[2..4])?,
        be_u16(&bytes[4..6])?,
        bytes[6],
    ))
}

fn assert_header_range(vector: &Vector) -> Result<(), String> {
    if vector.body_range == (0..20) && vector.wire.len() == 20 {
        Ok(())
    } else {
        Err(format!(
            "{} has an invalid Hotline header range",
            vector.name
        ))
    }
}

fn assert_hotline_header(vector: &Vector, expected: HotlineHeader) -> Result<(), String> {
    if header_from_wire(vector.wire)? == expected {
        Ok(())
    } else {
        Err(format!(
            "{} Hotline context does not match wire",
            vector.name
        ))
    }
}

fn assert_hotline_tagged_field(vector: &Vector, expected: HotlineHeader) -> Result<(), String> {
    assert_hotline_header(vector, expected)?;
    if vector.wire.len() < 22 || vector.body_range != (22..vector.wire.len()) {
        return Err(format!("{} has an invalid Hotline body range", vector.name));
    }
    if usize::try_from(expected.data_size).ok() != Some(vector.wire.len() - 20) {
        return Err(format!(
            "{} Hotline data size does not match frame",
            vector.name
        ));
    }
    if be_u16(&vector.wire[20..22])? != 1 {
        return Err(format!(
            "{} tagged field does not have one parameter",
            vector.name
        ));
    }
    Ok(())
}

fn assert_hotline_parameters(vector: &Vector, expected: HotlineHeader) -> Result<(), String> {
    assert_hotline_header(vector, expected)?;
    if vector.body_range.start != 20 || vector.body_range.end != vector.wire.len() {
        return Err(format!("{} has an invalid Hotline body range", vector.name));
    }
    if usize::try_from(expected.data_size).ok() != Some(body(vector).len()) {
        return Err(format!(
            "{} Hotline data size does not match body",
            vector.name
        ));
    }
    Ok(())
}

fn assert_modbus_context(vector: &Vector, transaction_id: u16, unit_id: u8) -> Result<(), String> {
    let (wire_transaction_id, protocol_id, length, wire_unit_id) =
        modbus_header_from_wire(vector.wire)?;
    let actual_header = (
        wire_transaction_id,
        protocol_id,
        usize::from(length) + 6,
        wire_unit_id,
        vector.body_range.start,
        vector.body_range.end,
    );
    let expected_header = (
        transaction_id,
        0,
        vector.wire.len(),
        unit_id,
        7,
        vector.wire.len(),
    );
    if actual_header == expected_header {
        Ok(())
    } else {
        Err(format!(
            "{} Modbus context does not match wire",
            vector.name
        ))
    }
}

fn assert_outer_context(vector: &Vector) -> Result<(), String> {
    match (&vector.value, vector.context) {
        (Value::HotlineHeader(_), Context::None) => assert_header_range(vector),
        (Value::HotlineTaggedField { .. }, Context::Hotline(expected)) => {
            assert_hotline_tagged_field(vector, expected)
        }
        (Value::HotlineParameters { .. }, Context::Hotline(expected)) => {
            assert_hotline_parameters(vector, expected)
        }
        (
            Value::ModbusReadRequest { .. }
            | Value::ModbusReadResponse { .. }
            | Value::ModbusException { .. },
            Context::Modbus {
                transaction_id,
                unit_id,
            },
        ) => assert_modbus_context(vector, transaction_id, unit_id),
        _ => Err(format!(
            "{} has incompatible value and context",
            vector.name
        )),
    }
}

fn verify_backend(
    backend: &str,
    decode: fn(&Vector) -> Result<Observed, String>,
    encode: fn(&Vector) -> Result<Vec<u8>, String>,
) {
    for vector in VECTOR_CASES {
        assert_outer_context(vector).unwrap_or_else(|error| panic!("{backend}: {error}"));
        let actual = decode(vector)
            .unwrap_or_else(|error| panic!("{backend} decode {}: {error}", vector.name));
        assert_eq!(actual, Observed::from(vector.value), "{}", vector.name);
        let encoded = encode(vector)
            .unwrap_or_else(|error| panic!("{backend} encode {}: {error}", vector.name));
        assert_eq!(encoded, body(vector), "{backend} encoded {}", vector.name);
    }
}

fn assert_fragment_assembly(vector: &Vector) {
    let Some(frames) = vector.fragment_frames else {
        return;
    };
    let expected_header =
        expected_header(vector).unwrap_or_else(|error| panic!("{}: {error}", vector.name));
    let Some(expected_header) = expected_header else {
        panic!("{} has no Hotline fragment context", vector.name);
    };
    let mut assembled = Vec::new();
    for (index, frame) in frames.iter().enumerate() {
        let frame_header = header_from_wire(frame)
            .unwrap_or_else(|error| panic!("{} fragment {index}: {error}", vector.name));
        assert_eq!(
            frame_header.flags, expected_header.flags,
            "{} fragment {index}",
            vector.name
        );
        assert_eq!(
            frame_header.is_reply, expected_header.is_reply,
            "{} fragment {index}",
            vector.name
        );
        assert_eq!(
            frame_header.transaction_type, expected_header.transaction_type,
            "{} fragment {index}",
            vector.name
        );
        assert_eq!(
            frame_header.transaction_id, expected_header.transaction_id,
            "{} fragment {index}",
            vector.name
        );
        assert_eq!(
            frame_header.error_code, expected_header.error_code,
            "{} fragment {index}",
            vector.name
        );
        assert_eq!(
            frame_header.total_size, expected_header.total_size,
            "{} fragment {index}",
            vector.name
        );
        assert_eq!(
            usize::try_from(frame_header.data_size).ok(),
            Some(frame.len() - 20)
        );
        assembled.extend_from_slice(&frame[20..]);
    }
    assert_eq!(assembled, body(vector), "{} assembled body", vector.name);
}

#[test]
fn binrw_decodes_and_encodes_the_native_fixture_corpus() {
    verify_backend("binrw", binrw_backend::decode, binrw_backend::encode);
}

#[test]
fn bin_proto_decodes_and_encodes_the_native_fixture_corpus() {
    verify_backend(
        "bin-proto",
        bin_proto_backend::decode,
        bin_proto_backend::encode,
    );
}

#[test]
fn wire_rs_decodes_and_encodes_the_native_fixture_corpus() {
    verify_backend("wire-rs", wire_rs_backend::decode, wire_rs_backend::encode);
}

#[test]
fn split_hotline_frames_reconstruct_the_canonical_parameter_body() {
    let mut found_split_case = false;
    for vector in VECTOR_CASES {
        found_split_case |= vector.fragment_frames.is_some();
        assert_fragment_assembly(vector);
    }
    assert!(found_split_case, "split Hotline fixture is present");
}
