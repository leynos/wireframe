//! Admission checks that run before Deku's count-driven allocations.

use std::io::{self, Seek, SeekFrom, Write};

use deku::DekuError;

use crate::vectors::HotlineHeader;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Budgets {
    pub max_input_bytes: usize,
    pub max_output_bytes: usize,
    pub max_fields: usize,
    pub max_field_bytes: usize,
    pub max_total_bytes: usize,
    pub max_registers: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Resource {
    InputBytes,
    OutputBytes,
    FieldCount,
    FieldBytes,
    TotalBytes,
    RegisterCount,
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum NativeError {
    InvalidRange,
    WrongContext,
    Malformed(&'static str),
    Limit {
        resource: Resource,
        requested: usize,
        limit: usize,
    },
    Incomplete,
    Backend(DekuError),
}

pub(super) fn check(resource: Resource, requested: usize, limit: usize) -> Result<(), NativeError> {
    if requested > limit {
        return Err(NativeError::Limit {
            resource,
            requested,
            limit,
        });
    }
    Ok(())
}

pub(super) fn preflight_field(input: &[u8], budgets: Budgets) -> Result<usize, NativeError> {
    let length = usize::from(read_u16(input, 2)?);
    check(Resource::FieldBytes, length, budgets.max_field_bytes)?;
    let total = 4usize
        .checked_add(length)
        .ok_or(NativeError::InvalidRange)?;
    check(Resource::InputBytes, total, budgets.max_input_bytes)?;
    if input.len() < total {
        return Err(NativeError::Incomplete);
    }
    Ok(total)
}

pub(super) fn preflight_parameters(
    input: &[u8],
    header: HotlineHeader,
    budgets: Budgets,
) -> Result<(), NativeError> {
    let count = usize::from(read_u16(input, 0)?);
    check(Resource::FieldCount, count, budgets.max_fields)?;
    let total_limit = budgets
        .max_total_bytes
        .min(usize::try_from(header.total_size).unwrap_or(usize::MAX))
        .min(usize::try_from(header.data_size).unwrap_or(usize::MAX));
    let mut offset = 2usize;
    check(Resource::TotalBytes, offset, total_limit)?;
    check(Resource::InputBytes, offset, budgets.max_input_bytes)?;
    for _ in 0..count {
        let length_offset = offset.checked_add(2).ok_or(NativeError::InvalidRange)?;
        let length = usize::from(read_u16(input, length_offset)?);
        check(Resource::FieldBytes, length, budgets.max_field_bytes)?;
        offset = offset
            .checked_add(4)
            .and_then(|next| next.checked_add(length))
            .ok_or(NativeError::InvalidRange)?;
        check(Resource::TotalBytes, offset, total_limit)?;
        check(Resource::InputBytes, offset, budgets.max_input_bytes)?;
    }
    if input.len() < offset {
        return Err(NativeError::Incomplete);
    }
    Ok(())
}

pub(super) fn preflight_registers(input: &[u8], budgets: Budgets) -> Result<(), NativeError> {
    let byte_count = usize::from(*input.get(1).ok_or(NativeError::Incomplete)?);
    if !byte_count.is_multiple_of(2) {
        return Err(NativeError::Malformed("odd Modbus register byte count"));
    }
    check(
        Resource::RegisterCount,
        byte_count / 2,
        budgets.max_registers,
    )?;
    let expected = 2usize
        .checked_add(byte_count)
        .ok_or(NativeError::InvalidRange)?;
    check(Resource::InputBytes, expected, budgets.max_input_bytes)?;
    if input.len() < expected {
        return Err(NativeError::Incomplete);
    }
    Ok(())
}

fn read_u16(input: &[u8], offset: usize) -> Result<u16, NativeError> {
    let end = offset.checked_add(2).ok_or(NativeError::InvalidRange)?;
    let bytes = input.get(offset..end).ok_or(NativeError::Incomplete)?;
    Ok(u16::from_be_bytes([bytes[0], bytes[1]]))
}

pub(super) struct BoundedSink {
    bytes: Vec<u8>,
    limit: usize,
    rejected_len: Option<usize>,
}

impl BoundedSink {
    pub fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            limit,
            rejected_len: None,
        }
    }

    pub fn limit(&self) -> usize { self.limit }

    pub fn rejected_len(&self) -> Option<usize> { self.rejected_len }

    pub fn into_bytes(self) -> Vec<u8> { self.bytes }
}

impl Write for BoundedSink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let Some(next_len) = self.bytes.len().checked_add(bytes.len()) else {
            self.rejected_len = Some(usize::MAX);
            return Err(io::ErrorKind::WriteZero.into());
        };
        if next_len > self.limit {
            self.rejected_len = Some(next_len);
            return Err(io::ErrorKind::WriteZero.into());
        }
        self.bytes
            .try_reserve(bytes.len())
            .map_err(io::Error::other)?;
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}

impl Seek for BoundedSink {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        match position {
            SeekFrom::Current(0) => u64::try_from(self.bytes.len()).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidInput, "sink position exceeds u64")
            }),
            _ => Err(io::ErrorKind::Unsupported.into()),
        }
    }
}
