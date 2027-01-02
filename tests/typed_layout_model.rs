//! Exercise the same proposed READ operation as the guide and UI fixture.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

include!("common/typed_layout_model.inc");

use bytes::BufMut;
use model::{Fault, Header, READ, Reply, Request, digit};
use proptest::prelude::*;

#[test]
fn digit_domain_and_allowance_precedence() {
    for allowance in 0..=4 {
        for value in u8::MIN..=u8::MAX {
            let expected = match (allowance, value) {
                (0, _) => Err(Fault::Limit),
                (_, 0..=9) => Ok(value),
                _ => Err(Fault::Malformed),
            };
            assert_eq!(digit(&[value], allowance), expected);
        }
    }
}

proptest! {
    #[test]
    fn read_checks_operation_and_body_shape(
        operation in prop_oneof![Just(3_u8), any::<u8>()],
        has_digit in any::<bool>(),
        address_bytes in any::<[u8; 2]>(),
        value in prop_oneof![0_u8..=9, any::<u8>()],
        length in 0_usize..=4,
    ) {
        let header = Header { operation, has_digit };
        let [hi, lo] = address_bytes;
        let address = (u16::from(hi) << 8) | u16::from(lo);
        let bytes = [hi, lo, value, 0];
        let body = bytes.get(..length).expect("generated length fits");
        let decoded = READ.decode(header, body, 1);
        let required = 2 + usize::from(has_digit);
        if operation != 3 {
            prop_assert_eq!(decoded, Err(Fault::Unsupported));
        } else if length < required {
            prop_assert_eq!(decoded, Err(Fault::Malformed));
        } else if length > required {
            prop_assert_eq!(decoded, Err(Fault::Trailing));
        } else if has_digit && value > 9 {
            prop_assert_eq!(decoded, Err(Fault::Malformed));
        } else {
            let request = decoded.expect("valid READ");
            prop_assert_eq!(request.address, address);
            prop_assert_eq!(request.digit, has_digit.then_some(value));
            let mut encoded = Vec::with_capacity(required);
            encoded.put_u16(request.address);
            encoded.extend(request.digit);
            prop_assert_eq!(encoded, body);
            let handler: fn(Request) -> Reply = READ.handler;
            prop_assert_eq!(handler(request), Reply(address == 7));
        }
    }
}
