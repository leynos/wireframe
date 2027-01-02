//! Check the private field adapter's byte and bit operations independently.
//! These witnesses protect the helpers used by `LayoutReader` and
//! `LayoutWriter` from regressions in width, endian and boundary handling.

use bytes::{BufMut, BytesMut};
use proptest::prelude::*;

use super::{read_bits, read_integer, write_bits, write_integer};
use crate::{frame::Endianness, layout::LayoutError};

proptest! {
    #[test]
    fn integer_fields_match_independent_network_and_little_endian_bytes(
        raw in any::<u64>(),
        width in 1usize..=8,
    ) {
        let value = raw & value_mask_for_byte_width(width);
        let mut big_endian = vec![0u8; width];
        let mut little_endian = vec![0u8; width];

        prop_assert!(write_integer(&mut big_endian, Endianness::Big, value).is_ok());
        prop_assert!(write_integer(&mut little_endian, Endianness::Little, value).is_ok());

        let mut expected_big = BytesMut::with_capacity(width);
        expected_big.put_uint(value, width);
        let mut expected_little = BytesMut::with_capacity(width);
        expected_little.put_uint_le(value, width);
        prop_assert_eq!(big_endian.as_slice(), expected_big.as_ref());
        prop_assert_eq!(little_endian.as_slice(), expected_little.as_ref());
        prop_assert_eq!(read_integer(&big_endian, Endianness::Big).ok(), Some(value));
        prop_assert_eq!(read_integer(&little_endian, Endianness::Little).ok(), Some(value));
    }

    #[test]
    fn bit_fields_match_an_independent_bit_vector_witness(
        source in any::<[u8; 16]>(),
        start in 0usize..=63,
        width in 1u8..=64,
        raw in any::<u64>(),
    ) {
        let value = raw & value_mask_for_bit_width(width);
        let expected = patch_bits_as_boolean_vector(&source, start, width, value)
            .ok_or_else(|| TestCaseError::fail("generated bit range must fit"))?;
        let mut encoded = source.to_vec();

        prop_assert!(write_bits(&mut encoded, start, width, value).is_ok());
        prop_assert_eq!(&encoded, &expected);
        prop_assert_eq!(read_bits(&encoded, start, width).ok(), Some(value));
        prop_assert_eq!(
            read_bits(&source, start, width).ok(),
            read_bits_as_boolean_vector(&source, start, width),
        );
    }
}

#[test]
fn integer_width_and_value_failures_leave_output_untouched() {
    let mut output = [0xa5];
    let too_wide_value = write_integer(&mut output, Endianness::Big, 0x100);
    assert!(
        matches!(too_wide_value, Err(LayoutError::Output)),
        "reject oversized value"
    );
    assert_eq!(output, [0xa5], "preserve destination");

    assert!(
        matches!(
            read_integer(&[], Endianness::Big),
            Err(LayoutError::Malformed)
        ),
        "reject empty integer"
    );
    assert!(
        matches!(
            read_integer(&[0; 9], Endianness::Big),
            Err(LayoutError::Malformed)
        ),
        "reject oversized width"
    );
}

#[test]
fn bit_width_and_value_failures_leave_output_untouched() {
    let mut output = [0xb6];
    let too_wide_value = write_bits(&mut output, 0, 4, 0x10);
    assert!(
        matches!(too_wide_value, Err(LayoutError::Output)),
        "reject excess bits"
    );
    assert_eq!(output, [0xb6], "preserve neighbouring bits");

    assert!(
        matches!(read_bits(&[0], 0, 0), Err(LayoutError::Malformed)),
        "reject empty bit field"
    );
    assert!(
        matches!(read_bits(&[0], 0, 65), Err(LayoutError::Malformed)),
        "reject more than 64 bits"
    );
}

#[test]
fn truncated_bit_ranges_report_missing_bits_without_partial_writes() {
    assert!(
        matches!(
            read_bits(&[0b1011_0110], 4, 5),
            Err(LayoutError::Incomplete { bits: 1 }),
        ),
        "report the exact shortfall"
    );

    let mut output = [0b1011_0110];
    let result = write_bits(&mut output, 4, 5, 0b1_0000);
    assert!(
        matches!(result, Err(LayoutError::Incomplete { bits: 1 })),
        "reject truncated output"
    );
    assert_eq!(output, [0b1011_0110], "avoid a partial write");
}

fn value_mask_for_byte_width(width: usize) -> u64 {
    if width == 8 {
        u64::MAX
    } else {
        (1u64 << (width * 8)) - 1
    }
}

fn value_mask_for_bit_width(width: u8) -> u64 {
    if width == 64 {
        u64::MAX
    } else {
        (1u64 << width) - 1
    }
}

fn patch_bits_as_boolean_vector(
    source: &[u8],
    start: usize,
    width: u8,
    value: u64,
) -> Option<Vec<u8>> {
    let end = start.checked_add(usize::from(width))?;
    let mut bits = unpack_as_msb_first_booleans(source);
    if end > bits.len() {
        return None;
    }
    for offset in 0..usize::from(width) {
        let bit_index = start.checked_add(offset)?;
        let shift = usize::from(width) - 1 - offset;
        let bit = ((value >> shift) & 1) != 0;
        *bits.get_mut(bit_index)? = bit;
    }
    Some(pack_msb_first_booleans(&bits, source.len()))
}

fn read_bits_as_boolean_vector(source: &[u8], start: usize, width: u8) -> Option<u64> {
    let end = start.checked_add(usize::from(width))?;
    let bits = unpack_as_msb_first_booleans(source);
    if end > bits.len() {
        return None;
    }
    let mut value = 0u64;
    for bit_index in start..end {
        value = (value << 1) | u64::from(*bits.get(bit_index)?);
    }
    Some(value)
}

fn unpack_as_msb_first_booleans(source: &[u8]) -> Vec<bool> {
    source
        .iter()
        .flat_map(|byte| (0..8).map(move |shift| (byte & (1 << (7 - shift))) != 0))
        .collect()
}

fn pack_msb_first_booleans(bits: &[bool], byte_count: usize) -> Vec<u8> {
    let mut output = vec![0u8; byte_count];
    for (bit_index, bit) in bits.iter().enumerate() {
        if *bit {
            let byte_index = bit_index >> 3;
            let shift = 7 - (bit_index & 7);
            if let Some(byte) = output.get_mut(byte_index) {
                *byte |= 1 << shift;
            }
        }
    }
    output
}
