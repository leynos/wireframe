//! Modbus TCP application protocol (MBAP) header and frame types.
//!
//! An MBAP header is seven bytes: a two-byte transaction identifier, a
//! two-byte protocol identifier that must be zero, a two-byte length counting
//! the unit identifier and protocol data unit (PDU), and the unit identifier.
//! [`ModbusRequestFrame`] and [`ModbusResponseFrame`] are distinct types so a
//! decoded request can never be mistaken for an outbound reply.

use bytes::{Buf, BufMut, BytesMut};
use thiserror::Error;

/// Length of the MBAP header in bytes.
pub const MBAP_HEADER_LEN: usize = 7;

/// Largest protocol data unit Modbus TCP permits.
pub const MAX_PDU_LEN: usize = 253;

/// Largest value of the MBAP length field (unit identifier plus PDU).
pub const MAX_LENGTH_FIELD: u16 = 254;

/// Smallest legal value of the MBAP length field (unit identifier plus one
/// function-code byte).
pub const MIN_LENGTH_FIELD: u16 = 2;

/// Wire transaction identifier matched between a request and its reply.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct TransactionId(u16);

impl TransactionId {
    /// Build a transaction identifier from its wire value.
    #[must_use]
    pub const fn new(value: u16) -> Self { Self(value) }

    /// Return the wire value.
    #[must_use]
    pub const fn value(self) -> u16 { self.0 }
}

impl From<u16> for TransactionId {
    fn from(value: u16) -> Self { Self(value) }
}

impl From<TransactionId> for u16 {
    fn from(value: TransactionId) -> Self { value.0 }
}

/// Unit identifier addressing one slave or gateway behind a Modbus TCP server.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct UnitId(u8);

impl UnitId {
    /// Build a unit identifier from its wire value.
    #[must_use]
    pub const fn new(value: u8) -> Self { Self(value) }

    /// Return the wire value.
    #[must_use]
    pub const fn value(self) -> u8 { self.0 }
}

impl From<u8> for UnitId {
    fn from(value: u8) -> Self { Self(value) }
}

impl From<UnitId> for u8 {
    fn from(value: UnitId) -> Self { value.0 }
}

/// A Modbus protocol data unit: one function-code byte followed by data.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModbusPdu {
    /// Encoded PDU bytes.
    bytes: Vec<u8>,
}

impl ModbusPdu {
    /// Build a PDU from its encoded bytes.
    #[must_use]
    pub const fn new(bytes: Vec<u8>) -> Self { Self { bytes } }

    /// Return the function code, or `None` for an empty PDU.
    #[must_use]
    pub fn function_code(&self) -> Option<u8> { self.bytes.first().copied() }

    /// Return the data following the function code.
    #[must_use]
    pub fn data(&self) -> &[u8] { self.bytes.get(1..).unwrap_or_default() }

    /// Borrow the entire encoded PDU.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] { &self.bytes }

    /// Consume the PDU and return its bytes.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> { self.bytes }
}

/// Errors raised while parsing or encoding a Modbus TCP frame.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
#[non_exhaustive]
pub enum ModbusFrameError {
    /// The protocol identifier was not zero.
    #[error("modbus protocol identifier must be zero, got {0:#06x}")]
    InvalidProtocolId(u16),
    /// The declared length field was outside `2..=254`.
    #[error("modbus length field {0} is outside the legal range")]
    LengthOutOfRange(u16),
    /// A PDU exceeded the Modbus maximum or was empty.
    #[error("modbus pdu length {0} is outside the legal range")]
    PduLengthOutOfRange(usize),
}

/// Parsed MBAP header for one inbound frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MbapHeader {
    /// Transaction identifier the reply must echo.
    transaction_id: TransactionId,
    /// Unit identifier the request addressed.
    unit_id: UnitId,
    /// Declared number of bytes after the length field.
    length: u16,
}

impl MbapHeader {
    /// Parse and validate the seven-byte MBAP header.
    ///
    /// # Errors
    ///
    /// Returns [`ModbusFrameError::InvalidProtocolId`] for a non-zero protocol
    /// identifier, and [`ModbusFrameError::LengthOutOfRange`] when the length
    /// field is below two or above 254.
    pub fn parse(bytes: [u8; MBAP_HEADER_LEN]) -> Result<Self, ModbusFrameError> {
        let mut cursor = bytes.as_slice();
        let transaction_id = TransactionId::new(cursor.get_u16());
        let protocol_id = cursor.get_u16();
        if protocol_id != 0 {
            return Err(ModbusFrameError::InvalidProtocolId(protocol_id));
        }
        let length = cursor.get_u16();
        if !(MIN_LENGTH_FIELD..=MAX_LENGTH_FIELD).contains(&length) {
            return Err(ModbusFrameError::LengthOutOfRange(length));
        }
        let unit_id = UnitId::new(cursor.get_u8());
        Ok(Self {
            transaction_id,
            unit_id,
            length,
        })
    }

    /// Return the transaction identifier.
    #[must_use]
    pub const fn transaction_id(self) -> TransactionId { self.transaction_id }

    /// Return the unit identifier.
    #[must_use]
    pub const fn unit_id(self) -> UnitId { self.unit_id }

    /// Return the declared length field.
    #[must_use]
    pub const fn length(self) -> u16 { self.length }
}

/// A complete inbound Modbus TCP request frame.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModbusRequestFrame {
    /// Parsed header carrying the reply identifiers.
    header: MbapHeader,
    /// Application PDU including its function code.
    pdu: ModbusPdu,
}

impl ModbusRequestFrame {
    /// Build a request frame from its header and PDU.
    #[must_use]
    pub const fn new(header: MbapHeader, pdu: ModbusPdu) -> Self { Self { header, pdu } }

    /// Borrow the parsed header.
    #[must_use]
    pub const fn header(&self) -> &MbapHeader { &self.header }

    /// Borrow the PDU.
    #[must_use]
    pub const fn pdu(&self) -> &ModbusPdu { &self.pdu }

    /// Split into header and PDU.
    #[must_use]
    pub fn into_parts(self) -> (MbapHeader, ModbusPdu) { (self.header, self.pdu) }
}

/// A complete outbound Modbus TCP response frame.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModbusResponseFrame {
    /// Transaction identifier echoed from the request.
    transaction_id: TransactionId,
    /// Unit identifier echoed from the request.
    unit_id: UnitId,
    /// Application PDU including its function code.
    pdu: ModbusPdu,
}

impl ModbusResponseFrame {
    /// Build a response frame.
    #[must_use]
    pub const fn new(transaction_id: TransactionId, unit_id: UnitId, pdu: ModbusPdu) -> Self {
        Self {
            transaction_id,
            unit_id,
            pdu,
        }
    }

    /// Return the transaction identifier.
    #[must_use]
    pub const fn transaction_id(&self) -> TransactionId { self.transaction_id }

    /// Return the unit identifier.
    #[must_use]
    pub const fn unit_id(&self) -> UnitId { self.unit_id }

    /// Borrow the PDU.
    #[must_use]
    pub const fn pdu(&self) -> &ModbusPdu { &self.pdu }
}

/// Read the six-byte prefix the decoder validates before waiting for more.
fn peek_prefix(src: &[u8]) -> Option<(TransactionId, u16, u16)> {
    if src.len() < 6 {
        return None;
    }
    let mut cursor = src;
    let transaction_id = TransactionId::new(cursor.get_u16());
    let protocol_id = cursor.get_u16();
    let length = cursor.get_u16();
    Some((transaction_id, protocol_id, length))
}

/// Validate the prefix fields that bound the frame before waiting for more.
fn validate_prefix(protocol_id: u16, length: u16) -> Result<usize, ModbusFrameError> {
    if protocol_id != 0 {
        return Err(ModbusFrameError::InvalidProtocolId(protocol_id));
    }
    if !(MIN_LENGTH_FIELD..=MAX_LENGTH_FIELD).contains(&length) {
        return Err(ModbusFrameError::LengthOutOfRange(length));
    }
    Ok(usize::from(length))
}

/// Decode one complete request frame from `src`, or report that more bytes
/// are needed.
pub(crate) fn decode_request(
    src: &mut BytesMut,
) -> Result<Option<ModbusRequestFrame>, ModbusFrameError> {
    let Some((transaction_id, protocol_id, length)) = peek_prefix(src) else {
        return Ok(None);
    };
    let body = validate_prefix(protocol_id, length)?;
    let total = 6 + body;
    if src.len() < total {
        return Ok(None);
    }
    let frame = src.split_to(total);
    let mut cursor: &[u8] = frame.as_ref();
    let _transaction_id = cursor.get_u16();
    let _protocol_id = cursor.get_u16();
    let _length = cursor.get_u16();
    let unit_id = UnitId::new(cursor.get_u8());
    let pdu_bytes = cursor.to_vec();
    if pdu_bytes.is_empty() || pdu_bytes.len() > MAX_PDU_LEN {
        return Err(ModbusFrameError::PduLengthOutOfRange(pdu_bytes.len()));
    }
    let header = MbapHeader {
        transaction_id,
        unit_id,
        length: u16::try_from(body).map_err(|_| ModbusFrameError::LengthOutOfRange(length))?,
    };
    Ok(Some(ModbusRequestFrame {
        header,
        pdu: ModbusPdu::new(pdu_bytes),
    }))
}

/// Encode one response frame into `dst`.
pub(crate) fn encode_response(
    frame: &ModbusResponseFrame,
    dst: &mut BytesMut,
) -> Result<(), ModbusFrameError> {
    let pdu_len = frame.pdu.as_bytes().len();
    if pdu_len == 0 || pdu_len > MAX_PDU_LEN {
        return Err(ModbusFrameError::PduLengthOutOfRange(pdu_len));
    }
    let length =
        u16::try_from(pdu_len + 1).map_err(|_| ModbusFrameError::PduLengthOutOfRange(pdu_len))?;
    dst.put_u16(frame.transaction_id.value());
    dst.put_u16(0);
    dst.put_u16(length);
    dst.put_u8(frame.unit_id.value());
    dst.put_slice(frame.pdu.as_bytes());
    Ok(())
}
