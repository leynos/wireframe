//! Deku-derived peer layouts and the exact-consumption boundary.

use deku::{
    DekuError,
    no_std_io::ErrorKind,
    prelude::{DekuRead, DekuReader, DekuWrite, DekuWriter, Reader, Writer},
};

use super::limits::{BoundedSink, NativeError, Resource};
use crate::vectors::HotlineHeader;

#[derive(Clone, Copy, Debug, DekuRead, DekuWrite)]
#[deku(endian = "big")]
pub(super) struct HeaderLayout {
    flags: u8,
    reply_marker: u8,
    transaction_type: u16,
    transaction_id: u32,
    error_code: u32,
    total_size: u32,
    data_size: u32,
}

impl TryFrom<HeaderLayout> for HotlineHeader {
    type Error = NativeError;

    fn try_from(header: HeaderLayout) -> Result<Self, Self::Error> {
        let is_reply = match header.reply_marker {
            0 => false,
            1 => true,
            _ => {
                return Err(NativeError::Malformed(
                    "Hotline reply marker must be 0 or 1",
                ));
            }
        };
        Ok(Self {
            flags: header.flags,
            is_reply,
            transaction_type: header.transaction_type,
            transaction_id: header.transaction_id,
            error_code: header.error_code,
            total_size: header.total_size,
            data_size: header.data_size,
        })
    }
}

impl From<HotlineHeader> for HeaderLayout {
    fn from(header: HotlineHeader) -> Self {
        Self {
            flags: header.flags,
            reply_marker: u8::from(header.is_reply),
            transaction_type: header.transaction_type,
            transaction_id: header.transaction_id,
            error_code: header.error_code,
            total_size: header.total_size,
            data_size: header.data_size,
        }
    }
}

#[derive(Debug, DekuRead, DekuWrite)]
#[deku(endian = "big")]
pub(super) struct TaggedFieldLayout {
    pub tag: u16,
    length: u16,
    #[deku(count = "length")]
    pub value: Vec<u8>,
}

#[derive(Debug, DekuRead, DekuWrite)]
pub(super) struct ParameterListLayout {
    #[deku(endian = "big")]
    count: u16,
    #[deku(count = "count")]
    pub fields: Vec<TaggedFieldLayout>,
}

impl ParameterListLayout {
    pub fn new(fields: Vec<TaggedFieldLayout>) -> Result<Self, NativeError> {
        let count = u16::try_from(fields.len()).map_err(|_| NativeError::Limit {
            resource: Resource::FieldCount,
            requested: fields.len(),
            limit: usize::from(u16::MAX),
        })?;
        Ok(Self { count, fields })
    }
}

impl TaggedFieldLayout {
    pub fn new(tag: u16, value: Vec<u8>) -> Result<Self, NativeError> {
        let length = u16::try_from(value.len()).map_err(|_| NativeError::Limit {
            resource: Resource::FieldBytes,
            requested: value.len(),
            limit: usize::from(u16::MAX),
        })?;
        Ok(Self { tag, length, value })
    }
}

#[derive(Debug, DekuRead, DekuWrite)]
#[deku(endian = "big")]
pub(super) struct ReadRequestLayout {
    pub function: u8,
    pub start_address: u16,
    pub quantity: u16,
}

#[derive(Debug, DekuRead, DekuWrite)]
#[deku(endian = "big")]
pub(super) struct ReadResponseLayout {
    pub function: u8,
    byte_count: u8,
    #[deku(count = "byte_count / 2")]
    pub registers: Vec<u16>,
}

impl ReadResponseLayout {
    pub fn new(function: u8, registers: &[u16]) -> Result<Self, NativeError> {
        let byte_count = registers
            .len()
            .checked_mul(2)
            .ok_or(NativeError::InvalidRange)?;
        let byte_count = u8::try_from(byte_count).map_err(|_| NativeError::Limit {
            resource: Resource::RegisterCount,
            requested: registers.len(),
            limit: usize::from(u8::MAX) / 2,
        })?;
        Ok(Self {
            function,
            byte_count,
            registers: registers.to_vec(),
        })
    }
}

#[derive(Debug, DekuRead, DekuWrite)]
#[deku(endian = "big")]
pub(super) struct ExceptionLayout {
    pub function: u8,
    pub exception_code: u8,
}

#[derive(Debug, DekuRead, DekuWrite, Eq, PartialEq)]
#[deku(bit_order = "msb", ctx = "with_tail: bool")]
pub(super) struct MixedLayout {
    #[deku(bits = "3")]
    pub prefix: u8,
    #[deku(bits = "5")]
    pub suffix: u8,
    #[deku(endian = "little")]
    pub little_endian_word: u16,
    #[deku(cond = "with_tail")]
    pub tail: Option<u8>,
}

#[derive(Debug, DekuRead, DekuWrite, Eq, PartialEq)]
#[deku(bit_order = "msb")]
pub(super) struct FinalizedBits {
    #[deku(bits = "3")]
    pub value: u8,
}

pub(super) struct Report<'a, T> {
    pub value: T,
    pub consumed_bits: usize,
    pub remaining: &'a [u8],
    pub remaining_bits: Vec<bool>,
    pub bit_offset: u8,
}

pub(super) fn read<T, C>(
    input: &[u8],
    context: C,
    max_bytes: usize,
) -> Result<Report<'_, T>, NativeError>
where
    for<'r> T: DekuReader<'r, C>,
{
    if input.len() > max_bytes {
        return Err(NativeError::Limit {
            resource: Resource::InputBytes,
            requested: input.len(),
            limit: max_bytes,
        });
    }
    let mut cursor = deku::no_std_io::Cursor::new(input);
    let mut reader = Reader::new(&mut cursor);
    let value = T::from_reader_with_ctx(&mut reader, context).map_err(map_read_error)?;
    let consumed_bits = reader.bits_read;
    let bit_offset = u8::try_from(consumed_bits % 8).map_err(|_| NativeError::InvalidRange)?;
    let remaining_bits = reader.rest();
    let cursor = reader.into_inner();
    let consumed_bytes =
        usize::try_from(cursor.position()).map_err(|_| NativeError::InvalidRange)?;
    let remaining = input
        .get(consumed_bytes..)
        .ok_or(NativeError::InvalidRange)?;
    Ok(Report {
        value,
        consumed_bits,
        remaining,
        remaining_bits,
        bit_offset,
    })
}

pub(super) fn append<T, C>(sink: &mut BoundedSink, value: &T, context: C) -> Result<(), NativeError>
where
    T: DekuWriter<C>,
{
    let limit = sink.limit();
    let mut writer = Writer::new(&mut *sink);
    let result = value
        .to_writer(&mut writer, context)
        .and_then(|()| writer.finalize());
    result.map_err(|error| {
        let attempted = sink
            .rejected_len()
            .unwrap_or_else(|| limit.saturating_add(1));
        map_write_error(error, attempted, limit)
    })
}

fn map_read_error(error: DekuError) -> NativeError {
    match error {
        DekuError::Incomplete(_) => NativeError::Incomplete,
        other => NativeError::Backend(other),
    }
}

fn map_write_error(error: DekuError, attempted: usize, limit: usize) -> NativeError {
    match error {
        DekuError::Io(ErrorKind::WriteZero) => NativeError::Limit {
            resource: Resource::OutputBytes,
            requested: attempted,
            limit,
        },
        DekuError::Io(kind) => NativeError::Backend(DekuError::Io(kind)),
        other => NativeError::Backend(other),
    }
}
