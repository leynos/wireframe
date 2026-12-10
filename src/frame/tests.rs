//! Unit tests for frame helpers.

use std::io;

use proptest::prelude::*;
use rstest::rstest;

use super::{conversion::*, format::*};

#[rstest]
#[case(vec![0x12], 1, Endianness::Big, 0x12)]
#[case(vec![0x12, 0x34], 2, Endianness::Big, 0x1234)]
#[case(vec![0x34, 0x12], 2, Endianness::Little, 0x1234)]
#[case(vec![0, 0, 0, 1], 4, Endianness::Big, 1)]
#[case(vec![1, 0, 0, 0], 4, Endianness::Little, 1)]
#[case(vec![0, 0, 0, 0, 0, 0, 0, 1], 8, Endianness::Big, 1)]
#[case(vec![1, 0, 0, 0, 0, 0, 0, 0], 8, Endianness::Little, 1)]
#[case(vec![0xFF], 1, Endianness::Big, 0xFF)]
#[case(vec![0xFF, 0xFF], 2, Endianness::Big, 0xFFFF)]
#[case(vec![0xFF, 0xFF, 0xFF, 0xFF], 4, Endianness::Big, 0xFFFF_FFFF)]
#[case(vec![0xFF; 8], 8, Endianness::Big, 0xFFFF_FFFF_FFFF_FFFF)]
// Trailing bytes beyond the declared prefix width must be ignored rather
// than rejected.
#[case(vec![0x12, 0x34, 0xFF, 0xFF], 2, Endianness::Big, 0x1234)]
#[case(vec![0x34, 0x12, 0xFF, 0xFF], 2, Endianness::Little, 0x1234)]
#[case(
    vec![0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0xFF],
    8,
    Endianness::Big,
    0x1122_3344_5566_7788
)]
#[case(vec![0xAB, 0xFF], 1, Endianness::Big, 0xAB)]
fn bytes_to_u64_ok(
    #[case] bytes: Vec<u8>,
    #[case] size: usize,
    #[case] endianness: Endianness,
    #[case] expected: u64,
) {
    assert_eq!(
        bytes_to_u64(&bytes, size, endianness).expect("failed to convert"),
        expected,
        "bytes_to_u64(&bytes, size, endianness).expect(\"failed to convert\") should equal \
         expected"
    );
}

#[rstest]
#[case(0x12usize, 1, Endianness::Big, vec![0x12])]
#[case(0x1234usize, 2, Endianness::Big, vec![0x12, 0x34])]
#[case(0x1234usize, 2, Endianness::Little, vec![0x34, 0x12])]
#[case(1usize, 4, Endianness::Big, vec![0, 0, 0, 1])]
#[case(1usize, 4, Endianness::Little, vec![1, 0, 0, 0])]
#[case(1usize, 8, Endianness::Big, vec![0, 0, 0, 0, 0, 0, 0, 1])]
#[case(1usize, 8, Endianness::Little, vec![1, 0, 0, 0, 0, 0, 0, 0])]
fn u64_to_bytes_ok(
    #[case] value: usize,
    #[case] size: usize,
    #[case] endianness: Endianness,
    #[case] expected: Vec<u8>,
) {
    let mut buf = [0u8; 8];
    let written = u64_to_bytes(value, size, endianness, &mut buf).expect("failed to encode u64");
    assert_eq!(written, size, "written should equal size");
    assert_eq!(
        buf.get(..written)
            .expect("written value must be within buffer bounds"),
        expected.as_slice(),
        "buf.get(..written) .expect(\"written value must be within buffer bounds\") should equal \
         expected.as_slice()"
    );
}

#[rstest]
#[case(vec![0x01], 2, Endianness::Big)]
#[case(vec![0x02, 0x03], 4, Endianness::Little)]
fn bytes_to_u64_short(#[case] bytes: Vec<u8>, #[case] size: usize, #[case] endianness: Endianness) {
    let err = bytes_to_u64(&bytes, size, endianness)
        .expect_err("short input must fail with UnexpectedEof");
    assert_eq!(
        err.kind(),
        io::ErrorKind::UnexpectedEof,
        "err.kind() should equal io::ErrorKind::UnexpectedEof"
    );
}

#[test]
fn bytes_to_u64_rejects_empty_input() {
    let err = bytes_to_u64(&[], 2, Endianness::Big).expect_err("empty slice must error");
    assert_eq!(
        err.kind(),
        io::ErrorKind::UnexpectedEof,
        "err.kind() should equal io::ErrorKind::UnexpectedEof"
    );
}

#[rstest]
#[case(vec![0x01, 0x02, 0x03], 3, Endianness::Big)]
#[case(vec![0x01, 0x02, 0x03], 3, Endianness::Little)]
fn bytes_to_u64_unsupported(
    #[case] bytes: Vec<u8>,
    #[case] size: usize,
    #[case] endianness: Endianness,
) {
    let err = bytes_to_u64(&bytes, size, endianness)
        .expect_err("unsupported size must fail with InvalidInput");
    assert_eq!(
        err.kind(),
        io::ErrorKind::InvalidInput,
        "err.kind() should equal io::ErrorKind::InvalidInput"
    );
}

#[rstest]
fn u64_to_bytes_large() {
    let mut buf = [0u8; 8];
    let err = u64_to_bytes(300, 1, Endianness::Big, &mut buf)
        .expect_err("value 300 must fail for 1-byte width (max 255)");
    assert_eq!(
        err.kind(),
        io::ErrorKind::InvalidInput,
        "err.kind() should equal io::ErrorKind::InvalidInput"
    );
}

#[test]
fn u64_to_bytes_zero_length() {
    let mut buf = [0u8; 8];
    let err = u64_to_bytes(0, 0, Endianness::Big, &mut buf)
        .expect_err("u64_to_bytes must fail if length is zero");
    assert_eq!(
        err.kind(),
        io::ErrorKind::InvalidInput,
        "err.kind() should equal io::ErrorKind::InvalidInput"
    );
}

#[test]
fn u64_to_bytes_rejects_oversized_prefix() {
    let mut buf = [0u8; 8];
    let err = u64_to_bytes(1, 9, Endianness::Big, &mut buf)
        .expect_err("unsupported prefix size must fail");
    assert_eq!(
        err.kind(),
        io::ErrorKind::InvalidInput,
        "err.kind() should equal io::ErrorKind::InvalidInput"
    );
}

#[rstest]
#[case(1usize, 3, Endianness::Big)]
#[case(1usize, 3, Endianness::Little)]
fn u64_to_bytes_unsupported(
    #[case] value: usize,
    #[case] size: usize,
    #[case] endianness: Endianness,
) {
    let mut buf = [0u8; 8];
    let err = u64_to_bytes(value, size, endianness, &mut buf)
        .expect_err("unsupported size must fail with InvalidInput");
    assert_eq!(
        err.kind(),
        io::ErrorKind::InvalidInput,
        "err.kind() should equal io::ErrorKind::InvalidInput"
    );
}

#[rstest]
#[case(0x1234usize, 4, Endianness::Big)]
#[case(0x1234usize, 4, Endianness::Little)]
fn u64_to_bytes_zeroes_remainder(
    #[case] value: usize,
    #[case] size: usize,
    #[case] endianness: Endianness,
) {
    let mut buf = [0xaau8; 8];
    u64_to_bytes(value, size, endianness, &mut buf)
        .expect("conversion should succeed for valid size");
    assert!(
        buf.get(size..)
            .expect("size must be within buffer bounds")
            .iter()
            .all(|&b| b == 0),
        "assertion failed: buf.get(size..) .expect(\"size must be within buffer bounds\") .iter() \
         .all(|&b| b == 0)"
    );
}

/// Byte order in either supported polarity, for prefix round-trip properties.
fn prefix_endianness() -> impl Strategy<Value = Endianness> {
    prop_oneof![Just(Endianness::Big), Just(Endianness::Little)]
}

/// Prefix widths paired with a value each one can represent exactly.
fn representable_prefix_cases() -> impl Strategy<Value = (usize, usize, Endianness)> {
    prop_oneof![Just(1usize), Just(2), Just(4), Just(8)].prop_flat_map(|size| {
        let maximum = match size {
            1 => usize::from(u8::MAX),
            2 => usize::from(u16::MAX),
            4 => usize::try_from(u32::MAX).unwrap_or(usize::MAX),
            _ => usize::try_from(u64::MAX).unwrap_or(usize::MAX),
        };
        (Just(size), 0..=maximum, prefix_endianness())
    })
}

/// Prefix widths paired with a value one greater than each can represent.
///
/// The four-byte case only exists where `usize` is wider than 32 bits;
/// below that it is omitted rather than filtered, so the union never holds a
/// branch that cannot satisfy its own range.
fn oversized_prefix_cases() -> impl Strategy<Value = (usize, usize, Endianness)> {
    // A four-byte prefix cannot overflow a 32-bit `usize`, so that branch is
    // absent rather than filtered: `prop_filter` would keep drawing `Just(4)`
    // on such a target and exhaust the rejection budget without ever
    // exercising the encoder.
    let size = if usize::BITS > 32 {
        prop_oneof![Just(1usize), Just(2), Just(4)].boxed()
    } else {
        prop_oneof![Just(1usize), Just(2)].boxed()
    };
    size.prop_flat_map(|prefix_width| {
        let minimum = match prefix_width {
            1 => usize::from(u8::MAX) + 1,
            2 => usize::from(u16::MAX) + 1,
            _ => {
                usize::try_from(u32::MAX)
                    .expect("a four-byte overflow value requires usize wider than 32 bits")
                    + 1
            }
        };
        (
            Just(prefix_width),
            minimum..=usize::MAX,
            prefix_endianness(),
        )
    })
}

proptest! {
    /// Variable-width prefixes preserve representable values in either byte order.
    #[test]
    fn variable_width_prefixes_round_trip((size, value, endianness) in representable_prefix_cases()) {
        let mut encoded = [0u8; 8];
        let written = u64_to_bytes(value, size, endianness, &mut encoded)
            .expect("generated value fits its prefix width");
        let encoded_prefix = encoded
            .get(..written)
            .expect("prefix encoder reports an in-bounds byte count");
        let decoded = bytes_to_u64(encoded_prefix, size, endianness)
            .expect("encoded prefix has the requested width");

        prop_assert_eq!(decoded, u64::try_from(value).expect("generated value fits in u64"));
    }

    /// Values above any representable supported prefix are rejected explicitly.
    #[test]
    fn variable_width_prefixes_reject_oversized_values((size, value, endianness) in oversized_prefix_cases()) {
        let mut encoded = [0u8; 8];
        let error = u64_to_bytes(value, size, endianness, &mut encoded)
            .expect_err("value exceeds the selected prefix width");

        prop_assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    /// A non-empty suffix beyond the declared prefix width never changes the
    /// decoded value, for every supported width and byte order.
    #[test]
    fn bytes_to_u64_ignores_trailing_bytes(
        (size, value, endianness) in representable_prefix_cases(),
        suffix in prop::collection::vec(any::<u8>(), 1..=8),
    ) {
        let mut encoded = [0u8; 8];
        let written = u64_to_bytes(value, size, endianness, &mut encoded)
            .expect("generated value fits its prefix width");
        let mut with_suffix = encoded
            .get(..written)
            .expect("prefix encoder reports an in-bounds byte count")
            .to_vec();
        with_suffix.extend_from_slice(&suffix);

        let decoded = bytes_to_u64(&with_suffix, size, endianness)
            .expect("trailing bytes must not affect decoding");
        prop_assert_eq!(decoded, u64::try_from(value).expect("generated value fits in u64"));
    }
}
