//! Exhaustive count and boundary checks for native layout preflight.

use super::{
    HotlineHeader,
    limits::{
        Budgets,
        NativeError,
        Resource,
        preflight_field,
        preflight_parameters,
        preflight_registers,
    },
};

const MAX_FIELD_BYTES: usize = 255;
const MAX_PARAMETER_COUNT: usize = 255;

const BUDGETS: Budgets = Budgets {
    max_input_bytes: 4096,
    max_output_bytes: 4096,
    max_fields: 256,
    max_field_bytes: 1024,
    max_total_bytes: 4096,
    max_registers: 125,
};

fn hotline_header(total_size: usize, data_size: usize) -> HotlineHeader {
    HotlineHeader {
        flags: 0,
        is_reply: false,
        transaction_type: 0,
        transaction_id: 0,
        error_code: 0,
        total_size: u32::try_from(total_size).expect("test size fits u32"),
        data_size: u32::try_from(data_size).expect("test size fits u32"),
    }
}

fn set_u16(bytes: &mut [u8], offset: usize, value: u16) {
    let encoded = value.to_be_bytes();
    bytes[offset..offset + 2].copy_from_slice(&encoded);
}

fn field_input(length: u16, available: usize) -> Vec<u8> {
    let mut field = vec![0; available.max(4)];
    set_u16(&mut field, 0, 7);
    set_u16(&mut field, 2, length);
    field
}

fn one_parameter(length: u16, available: usize) -> Vec<u8> {
    let mut input = 1u16.to_be_bytes().to_vec();
    input.extend(field_input(length, available.saturating_sub(2)));
    input
}

/// Vary only the declared quantity. The remaining bytes always accommodate
/// every admitted value, so a larger declaration must fail at the guard.
fn check_parameter_range(mut input: Vec<u8>, offset: usize, resource: Resource, limit: usize) {
    let policy = Budgets {
        max_input_bytes: input.len(),
        max_total_bytes: input.len(),
        max_fields: MAX_PARAMETER_COUNT,
        max_field_bytes: MAX_FIELD_BYTES,
        ..BUDGETS
    };
    let header = hotline_header(input.len(), input.len());
    for value in 0..=u16::MAX {
        set_u16(&mut input, offset, value);
        let requested = usize::from(value);
        let expected = if requested <= limit {
            Ok(())
        } else {
            Err(NativeError::Limit {
                resource,
                requested,
                limit,
            })
        };
        assert_eq!(
            preflight_parameters(&input, header, policy),
            expected,
            "{resource:?} declaration {requested}"
        );
    }
}

#[test]
fn every_u16_field_length_is_classified_before_short_input() {
    let mut input = field_input(0, 4 + MAX_FIELD_BYTES);
    let policy = Budgets {
        max_field_bytes: MAX_FIELD_BYTES,
        max_input_bytes: 4 + MAX_FIELD_BYTES,
        ..BUDGETS
    };

    for length in 0..=usize::from(u16::MAX) {
        set_u16(
            &mut input,
            2,
            u16::try_from(length).expect("enumerated length fits u16"),
        );
        let result = preflight_field(&input, policy);
        if length <= MAX_FIELD_BYTES {
            assert_eq!(
                result,
                Ok(4 + length),
                "field length {length} is admitted at the boundary"
            );
        } else {
            assert_eq!(
                result,
                Err(NativeError::Limit {
                    resource: Resource::FieldBytes,
                    requested: length,
                    limit: MAX_FIELD_BYTES,
                }),
                "field length {length} is refused before input completeness"
            );
        }
    }
}

#[test]
fn tagged_field_checks_length_and_input_limits_at_their_boundaries() {
    let input = field_input(3, 7);
    for limit in [2, 3, 4] {
        let policy = Budgets {
            max_field_bytes: limit,
            ..BUDGETS
        };
        let result = preflight_field(&input, policy);
        if limit < 3 {
            assert_eq!(
                result,
                Err(NativeError::Limit {
                    resource: Resource::FieldBytes,
                    requested: 3,
                    limit,
                }),
                "field size is checked before the aggregate input budget"
            );
        } else {
            assert_eq!(result, Ok(7), "field fits at and above its limit");
        }
    }

    for limit in [6, 7, 8] {
        let policy = Budgets {
            max_input_bytes: limit,
            ..BUDGETS
        };
        let result = preflight_field(&input, policy);
        if limit < 7 {
            assert_eq!(
                result,
                Err(NativeError::Limit {
                    resource: Resource::InputBytes,
                    requested: 7,
                    limit,
                }),
                "input budget refusal precedes truncation"
            );
        } else {
            assert_eq!(result, Ok(7), "input fits at and above its limit");
        }
    }

    for available in 0..4 {
        assert_eq!(
            preflight_field(&[0; 4][..available], BUDGETS),
            Err(NativeError::Incomplete),
            "field header needs four bytes"
        );
    }
    assert_eq!(
        preflight_field(&field_input(3, 6), BUDGETS),
        Err(NativeError::Incomplete),
        "an admitted length with one missing body byte is incomplete"
    );
}

#[test]
fn every_u16_parameter_count_is_classified_before_field_reads() {
    // Each empty field has a two-byte tag and two-byte length.
    let input = vec![0; 2 + MAX_PARAMETER_COUNT * 4];
    check_parameter_range(input, 0, Resource::FieldCount, MAX_PARAMETER_COUNT);
}

#[test]
fn every_u16_parameter_field_length_is_classified_before_short_input() {
    let input = one_parameter(0, 6 + MAX_FIELD_BYTES);
    check_parameter_range(input, 4, Resource::FieldBytes, MAX_FIELD_BYTES);
}

#[test]
fn parameter_total_and_input_limits_use_the_exact_wire_extent() {
    let input = one_parameter(1, 7);
    let exact = 7;

    for limit in [exact - 1, exact, exact + 1] {
        let configured_total = Budgets {
            max_total_bytes: limit,
            ..BUDGETS
        };
        assert_total_boundary(
            "configured total",
            limit,
            preflight_parameters(&input, hotline_header(100, 100), configured_total),
        );
        assert_total_boundary(
            "header total",
            limit,
            preflight_parameters(&input, hotline_header(limit, 100), BUDGETS),
        );
        assert_total_boundary(
            "header data",
            limit,
            preflight_parameters(&input, hotline_header(100, limit), BUDGETS),
        );

        let input_policy = Budgets {
            max_input_bytes: limit,
            ..BUDGETS
        };
        let input_result = preflight_parameters(&input, hotline_header(100, 100), input_policy);
        if limit < exact {
            assert_eq!(
                input_result,
                Err(NativeError::Limit {
                    resource: Resource::InputBytes,
                    requested: exact,
                    limit
                }),
                "aggregate input refusal precedes truncation"
            );
        } else {
            assert_eq!(input_result, Ok(()), "input fits at and above its limit");
        }
    }

    for available in 0..2 {
        assert_eq!(
            preflight_parameters(&[0; 2][..available], hotline_header(100, 100), BUDGETS),
            Err(NativeError::Incomplete),
            "count header truncation is reported before field parsing"
        );
    }
    assert_eq!(
        preflight_parameters(&input[..6], hotline_header(100, 100), BUDGETS),
        Err(NativeError::Incomplete),
        "field value truncation is reported after admission checks"
    );
}

fn assert_total_boundary(name: &str, limit: usize, result: Result<(), NativeError>) {
    if limit < 7 {
        assert_eq!(
            result,
            Err(NativeError::Limit {
                resource: Resource::TotalBytes,
                requested: 7,
                limit
            }),
            "{name} cap is checked after field sizing"
        );
    } else {
        assert_eq!(result, Ok(()), "{name} cap admits the complete field");
    }
}

#[test]
fn every_modbus_byte_count_is_classified_with_parity_first() {
    let mut input = vec![0; 2 + usize::from(u8::MAX)];
    let policy = Budgets {
        max_input_bytes: input.len(),
        max_registers: usize::from(u8::MAX) / 2,
        ..BUDGETS
    };

    for byte_count in 0..=usize::from(u8::MAX) {
        input[1] = u8::try_from(byte_count).expect("enumerated byte count fits u8");
        let result = preflight_registers(&input, policy);
        if byte_count.is_multiple_of(2) {
            assert_eq!(
                result,
                Ok(()),
                "even byte count {byte_count} fits all encoded register slots"
            );
        } else {
            assert_eq!(
                result,
                Err(NativeError::Malformed("odd Modbus register byte count")),
                "odd byte count {byte_count} is malformed before allocation checks"
            );
        }
    }
}

#[test]
fn register_count_and_input_limits_cover_below_at_and_above() {
    let input = [3, 4, 0, 0, 0, 0];
    for limit in [1, 2, 3] {
        let policy = Budgets {
            max_registers: limit,
            ..BUDGETS
        };
        let result = preflight_registers(&input, policy);
        let expected = if limit < 2 {
            Err(NativeError::Limit {
                resource: Resource::RegisterCount,
                requested: 2,
                limit,
            })
        } else {
            Ok(())
        };
        assert_eq!(result, expected, "register count boundary {limit}");
    }

    for limit in [5, 6, 7] {
        let policy = Budgets {
            max_input_bytes: limit,
            ..BUDGETS
        };
        let result = preflight_registers(&input, policy);
        let expected = if limit < 6 {
            Err(NativeError::Limit {
                resource: Resource::InputBytes,
                requested: 6,
                limit,
            })
        } else {
            Ok(())
        };
        assert_eq!(result, expected, "register input boundary {limit}");
    }

    for available in 0..2 {
        assert_eq!(
            preflight_registers(&input[..available], BUDGETS),
            Err(NativeError::Incomplete),
            "register byte count needs the second header byte"
        );
    }
    assert_eq!(
        preflight_registers(&input[..5], BUDGETS),
        Err(NativeError::Incomplete),
        "an admitted byte count with one missing register byte is incomplete"
    );
}

proptest::proptest! {
    #[test]
    fn aggregate_limits_include_every_parameter(
        lengths in proptest::collection::vec(0u16..=64, 2..=16),
    ) {
        let count = u16::try_from(lengths.len()).expect("bounded field count");
        let mut input = count.to_be_bytes().to_vec();
        let mut total = 2;
        for length in lengths {
            let bytes = usize::from(length);
            total += 4 + bytes;
            input.extend(field_input(length, 4 + bytes));
        }
        let short = total - 1;
        let header = hotline_header(total, total);
        let rejection = || Err(NativeError::Limit {
            resource: Resource::TotalBytes,
            requested: total,
            limit: short,
        });
        let policy = Budgets { max_total_bytes: short, ..BUDGETS };
        proptest::prop_assert_eq!(preflight_parameters(&input, header, policy), rejection());
        let truncated = hotline_header(total, short);
        proptest::prop_assert_eq!(preflight_parameters(&input, truncated, BUDGETS), rejection());
        for limit in [total, total + 1] {
            let policy = Budgets { max_total_bytes: limit, ..BUDGETS };
            proptest::prop_assert_eq!(preflight_parameters(&input, header, policy), Ok(()));
        }
    }
}
