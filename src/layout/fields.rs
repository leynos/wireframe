//! Adapt bounded integer and bit-field operations for native layouts.
//! `LayoutReader` and `LayoutWriter` use these private Deku-backed helpers so
//! their public operations expose only the layout module's errors and bounds.

use deku::{
    ctx::{ByteSize, Endian},
    no_std_io::Cursor,
    prelude::{DekuReader, DekuWriter, Reader, Writer},
};

use super::LayoutError;
use crate::frame::Endianness;

/// Decode one fixed-width integer from its entire bounded byte slice.
///
/// The slice length is the field width. For example, big-endian `[0x12, 0x34]`
/// produces `Ok(0x1234)`, while little-endian produces `Ok(0x3412)`.
pub(super) fn read_integer(input: &[u8], order: Endianness) -> Result<u64, LayoutError> {
    validate_integer_width(input.len())?;

    let endian = deku_endian(order);
    let mut cursor = Cursor::new(input);
    let mut reader = Reader::new(&mut cursor);
    let value = u64::from_reader_with_ctx(&mut reader, (endian, ByteSize(input.len())))
        .map_err(LayoutError::read_failure)?;
    let consumed_bits = reader.bits_read;
    let cursor_end = reader.into_inner();
    let consumed_bytes =
        usize::try_from(cursor_end.position()).map_err(|_| LayoutError::Malformed)?;
    if consumed_bits != input.len() * 8 || consumed_bytes != input.len() {
        return Err(LayoutError::Malformed);
    }
    Ok(value)
}

/// Encode one integer into an exact, fixed-width byte slice.
///
/// Values must fit before the destination is touched. For example, encoding
/// `0x1234` into two big-endian bytes produces `[0x12, 0x34]`.
pub(super) fn write_integer(
    output: &mut [u8],
    order: Endianness,
    value: u64,
) -> Result<(), LayoutError> {
    let width = output.len();
    validate_integer_width(width)?;
    validate_integer_value(width, value)?;

    let endian = deku_endian(order);
    let mut cursor = Cursor::new(output);
    let written_bits = {
        let mut writer = Writer::new(&mut cursor);
        value
            .to_writer(&mut writer, (endian, ByteSize(width)))
            .map_err(LayoutError::write_failure)?;
        writer.finalize().map_err(LayoutError::write_failure)?;

        writer.bits_written
    };
    let position = usize::try_from(cursor.position()).map_err(|_| LayoutError::Output)?;
    if position != width || written_bits != width * 8 {
        return Err(LayoutError::Output);
    }
    Ok(())
}

/// Read an MSB-first field at an absolute bit offset without reading past input.
///
/// For example, reading four bits at offset 4 from `0b1011_0110` returns `6`.
pub(super) fn read_bits(input: &[u8], start: usize, width: u8) -> Result<u64, LayoutError> {
    validate_bit_width(width)?;
    let end = start
        .checked_add(usize::from(width))
        .ok_or(LayoutError::Malformed)?;
    let available_bits = input.len().checked_mul(8).ok_or(LayoutError::Limit)?;
    if end > available_bits {
        return Err(LayoutError::Incomplete {
            bits: end - available_bits,
        });
    }

    let mut value = 0u64;
    for bit_index in start..end {
        let byte_index = bit_index >> 3;
        let bit_in_byte = bit_index & 7;
        let shift = 7 - bit_in_byte;
        let byte = input.get(byte_index).ok_or(LayoutError::Malformed)?;
        let bit = (byte >> shift) & 1;
        value = (value << 1) | u64::from(bit);
    }
    Ok(value)
}

/// Write an MSB-first field after validating its complete destination range.
///
/// Bits outside the selected range are preserved. For example, writing `6` to
/// offset 4 with width 4 in `0b1011_0000` produces `0b1011_0110`.
pub(super) fn write_bits(
    output: &mut [u8],
    start: usize,
    width: u8,
    value: u64,
) -> Result<(), LayoutError> {
    validate_bit_width(width)?;
    validate_bit_value(width, value)?;

    let end = start
        .checked_add(usize::from(width))
        .ok_or(LayoutError::Malformed)?;
    let available_bits = output.len().checked_mul(8).ok_or(LayoutError::Limit)?;
    if end > available_bits {
        return Err(LayoutError::Incomplete {
            bits: end - available_bits,
        });
    }

    let bit_count = usize::from(width);
    for bit_offset in 0..bit_count {
        let bit_index = start + bit_offset;
        let byte_index = bit_index >> 3;
        let bit_in_byte = bit_index & 7;
        let shift = 7 - bit_in_byte;
        let mask = 1u8 << shift;
        let value_shift = bit_count - 1 - bit_offset;
        let bit_is_set = ((value >> value_shift) & 1) != 0;
        let byte = output.get_mut(byte_index).ok_or(LayoutError::Output)?;
        *byte = (*byte & !mask) | if bit_is_set { mask } else { 0 };
    }
    Ok(())
}

/// Reject empty integers and widths larger than the private word.
fn validate_integer_width(width: usize) -> Result<(), LayoutError> {
    if (1..=8).contains(&width) {
        Ok(())
    } else {
        Err(LayoutError::Malformed)
    }
}

/// Check the value before the backend can truncate it.
const fn validate_integer_value(width: usize, value: u64) -> Result<(), LayoutError> {
    if width == 8 || value >> (width * 8) == 0 {
        Ok(())
    } else {
        Err(LayoutError::Output)
    }
}

/// The bit accumulator holds at most one word.
fn validate_bit_width(width: u8) -> Result<(), LayoutError> {
    if (1..=64).contains(&width) {
        Ok(())
    } else {
        Err(LayoutError::Malformed)
    }
}

/// A full-width value needs no shift or truncation.
const fn validate_bit_value(width: u8, value: u64) -> Result<(), LayoutError> {
    if width == 64 || value >> width == 0 {
        Ok(())
    } else {
        Err(LayoutError::Output)
    }
}

/// Translate the public framing order at the private boundary.
const fn deku_endian(order: Endianness) -> Endian {
    match order {
        Endianness::Big => Endian::Big,
        Endianness::Little => Endian::Little,
    }
}

#[cfg(test)]
#[path = "fields/tests.rs"]
mod tests;
