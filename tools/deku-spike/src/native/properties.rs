//! Vary valid peer values and prove the sink boundary for each encoded size.

use deku::prelude::{DekuReader, DekuWriter};
use proptest::prelude::*;

use super::{
    BoundedSink,
    HeaderLayout,
    HotlineHeader,
    NativeError,
    ReadRequestLayout,
    ReadResponseLayout,
    Resource,
    append,
    layout::MixedLayout,
    read,
};

/// Check refusal below the required size, then verify both directions against
/// independently packed bytes at the boundary and with one spare byte.
fn round_trip<T, C>(value: &T, context: C, wire: &[u8]) -> T
where
    T: DekuWriter<C> + for<'r> DekuReader<'r, C>,
    C: Copy,
{
    let size = wire.len();
    let mut short = BoundedSink::new(size - 1);
    assert!(matches!(
        append(&mut short, value, context),
        Err(NativeError::Limit {
            resource: Resource::OutputBytes,
            ..
        })
    ));
    for limit in [size, size + 1] {
        let mut sink = BoundedSink::new(limit);
        append(&mut sink, value, context).expect("sufficient output budget");
        assert_eq!(sink.into_bytes(), wire);
    }
    let report = read::<T, C>(wire, context, size).expect("complete peer body");
    assert_eq!(report.consumed_bits, size * 8);
    assert!(report.remaining.is_empty() && report.remaining_bits.is_empty());
    report.value
}

proptest! {
    #[test]
    fn mixed_fields(
        prefix in 0u8..8,
        suffix in 0u8..32,
        word in any::<u16>(),
        tail in proptest::option::of(any::<u8>()),
    ) {
        let value = MixedLayout { prefix, suffix, little_endian_word: word, tail };
        let mut wire = vec![(prefix << 5) | suffix];
        wire.extend(word.to_le_bytes());
        wire.extend(tail);
        prop_assert_eq!(round_trip(&value, tail.is_some(), &wire), value);
    }

    #[test]
    fn hotline_header(
        flags in any::<u8>(),
        is_reply in any::<bool>(),
        transaction_type in any::<u16>(),
        transaction_id in any::<u32>(),
        status in any::<u32>(),
        total_size in any::<u32>(),
        present in any::<u32>(),
    ) {
        let error_code = if is_reply { status } else { 0 };
        let data_size = present.min(total_size);
        let header = HotlineHeader {
            flags, is_reply, transaction_type, transaction_id, error_code, total_size, data_size,
        };
        let mut wire = vec![flags, u8::from(is_reply)];
        wire.extend(transaction_type.to_be_bytes());
        for word in [transaction_id, error_code, total_size, data_size] {
            wire.extend(word.to_be_bytes());
        }
        let decoded = round_trip(&HeaderLayout::from(header), (), &wire);
        prop_assert_eq!(HotlineHeader::try_from(decoded).expect("valid header"), header);
    }

    #[test]
    fn modbus_request(
        address in any::<u16>(),
        quantity in 1u16..=125,
    ) {
        let start_address = address.min(u16::MAX - (quantity - 1));
        let request = ReadRequestLayout { function: 3, start_address, quantity };
        let mut wire = vec![3];
        wire.extend(start_address.to_be_bytes());
        wire.extend(quantity.to_be_bytes());
        let decoded = round_trip(&request, (), &wire);
        prop_assert_eq!((decoded.function, decoded.start_address, decoded.quantity),
                        (3, start_address, quantity));
    }

    #[test]
    fn modbus_response(registers in proptest::collection::vec(any::<u16>(), 1..=125)) {
        let response = ReadResponseLayout::new(3, &registers).expect("legal register count");
        let count = u8::try_from(2 * registers.len()).expect("one byte count");
        let mut wire = vec![3, count];
        wire.extend(registers.iter().flat_map(|word| word.to_be_bytes()));
        let decoded = round_trip(&response, (), &wire);
        prop_assert_eq!(decoded.function, 3);
        prop_assert_eq!(decoded.registers, registers);
    }
}
