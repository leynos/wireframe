//! Focused checks for vector round trips, limits, and bit-level completion.

use super::{
    layout::{FinalizedBits, HeaderLayout, MixedLayout, append, read},
    limits::{BoundedSink, Resource},
    *,
};
use crate::vectors::{Context, Protocol, VECTOR_CASES, Vector};

pub(super) const BUDGETS: Budgets = Budgets {
    max_input_bytes: 4096,
    max_output_bytes: 4096,
    max_fields: 256,
    max_field_bytes: 1024,
    max_total_bytes: 4096,
    max_registers: 125,
};

#[test]
fn independent_vectors_decode_exactly_and_encode_their_layout_ranges() {
    for vector in VECTOR_CASES {
        let body = &vector.wire[vector.body_range.clone()];
        let decoded = decode(vector, BUDGETS).expect("bounded vector decode");
        assert!(
            decoded.is_exact_for(body.len()),
            "{} left unread bytes",
            vector.name
        );
        assert_eq!(
            decoded.value,
            expected(vector.value),
            "{} decoded value",
            vector.name
        );
        assert_eq!(
            encode(vector, BUDGETS).expect("bounded vector encode"),
            body,
            "{} encoded bytes",
            vector.name
        );
    }
}

#[test]
fn over_budget_count_and_field_are_terminal_before_decode() {
    let budgets = Budgets {
        max_field_bytes: 1,
        ..BUDGETS
    };
    assert_eq!(
        decode(&OVERSIZED_PARAMETER_VECTOR, budgets),
        Err(NativeError::Limit {
            resource: Resource::FieldBytes,
            requested: 2,
            limit: 1,
        }),
    );

    let budgets = Budgets {
        max_fields: 0,
        ..BUDGETS
    };
    assert_eq!(
        decode(&OVERSIZED_PARAMETER_VECTOR, budgets),
        Err(NativeError::Limit {
            resource: Resource::FieldCount,
            requested: 1,
            limit: 0,
        }),
    );
}

#[test]
fn reader_reports_the_unconsumed_suffix_without_reparsing_it() {
    let parsed = decode(&TRAILING_PARAMETER_VECTOR, BUDGETS).expect("bounded parameter prefix");
    assert_eq!(parsed.remaining_bytes, &[0xff]);
    assert_eq!(parsed.consumed_bits, 56);
    assert_eq!(parsed.bit_offset, 0);
    assert!(!parsed.is_exact_for(8));
}

#[test]
fn mixed_endian_context_and_conditional_fields_round_trip() {
    let value = MixedLayout {
        prefix: 5,
        suffix: 17,
        little_endian_word: 0x1234,
        tail: Some(0x56),
    };
    let bytes = encode_probe(&value, true, 16).expect("bounded probe write");
    assert_eq!(bytes, [0xb1, 0x34, 0x12, 0x56]);
    let parsed = read::<MixedLayout, bool>(&bytes, true, 16).expect("probe read");
    assert_eq!(parsed.value, value);
    assert!(parsed.remaining.is_empty());

    let without_tail = MixedLayout {
        prefix: 5,
        suffix: 17,
        little_endian_word: 0x1234,
        tail: None,
    };
    let bytes = encode_probe(&without_tail, false, 16).expect("conditional omission");
    assert_eq!(bytes, [0xb1, 0x34, 0x12]);
    let parsed = read::<MixedLayout, bool>(&bytes, false, 16).expect("conditional read");
    assert_eq!(parsed.value, without_tail);
}

#[test]
fn writer_finalization_pads_partial_bits_and_reader_reports_them() {
    let bytes = encode_probe(&FinalizedBits { value: 5 }, (), 1).expect("padded output");
    assert_eq!(bytes, [0b1010_0000]);
    let parsed = read::<FinalizedBits, ()>(&bytes, (), 1).expect("partial-bit read");
    assert_eq!(parsed.consumed_bits, 3);
    assert_eq!(parsed.bit_offset, 3);
    assert_eq!(parsed.remaining, []);
    assert_eq!(parsed.remaining_bits, [false, false, false, false, false]);
    assert_eq!(8 - parsed.bit_offset, 5);
}

#[test]
fn output_limit_refusal_is_terminal_and_reports_the_attempted_size() {
    let mut sink = BoundedSink::new(1);
    let error = append(&mut sink, &HeaderLayout::from(header(22)), ())
        .expect_err("header exceeds the one-byte output budget");
    assert!(matches!(
        error,
        NativeError::Limit { resource: Resource::OutputBytes, requested, limit: 1 }
            if requested > 1
    ));
}

fn encode_probe<T, C>(value: &T, context: C, limit: usize) -> Result<Vec<u8>, NativeError>
where
    T: deku::DekuWriter<C>,
{
    let mut sink = BoundedSink::new(limit);
    append(&mut sink, value, context)?;
    Ok(sink.into_bytes())
}

fn expected(value: Value<'_>) -> NativeValue {
    match value {
        Value::HotlineHeader(header) => NativeValue::HotlineHeader(header),
        Value::HotlineTaggedField { tag, value } => NativeValue::HotlineTaggedField {
            tag,
            value: value.to_vec(),
        },
        Value::HotlineParameters { fields } => NativeValue::HotlineParameters {
            fields: fields
                .iter()
                .map(|field| OwnedField {
                    tag: field.tag,
                    value: field.value.to_vec(),
                })
                .collect(),
        },
        Value::ModbusReadRequest {
            function,
            start_address,
            quantity,
        } => NativeValue::ModbusReadRequest {
            function,
            start_address,
            quantity,
        },
        Value::ModbusReadResponse {
            function,
            registers,
        } => NativeValue::ModbusReadResponse {
            function,
            registers: registers.to_vec(),
        },
        Value::ModbusException {
            function,
            exception_code,
        } => NativeValue::ModbusException {
            function,
            exception_code,
        },
    }
}

fn header(data_size: u32) -> HotlineHeader {
    HotlineHeader {
        flags: 0,
        is_reply: false,
        transaction_type: 0,
        transaction_id: 0,
        error_code: 0,
        total_size: data_size,
        data_size,
    }
}

const OVERSIZED_HEADER: HotlineHeader = HotlineHeader {
    flags: 0,
    is_reply: false,
    transaction_type: 0,
    transaction_id: 0,
    error_code: 0,
    total_size: 8,
    data_size: 8,
};

const OVERSIZED_PARAMETER_WIRE: &[u8] = &[
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8, 0, 0, 0, 8, 0, 1, 0, 100, 0, 2, b'a', b'b',
];

const OVERSIZED_PARAMETER_VECTOR: Vector = Vector {
    name: "over-budget-parameter",
    protocol: Protocol::Hotline,
    context: Context::Hotline(OVERSIZED_HEADER),
    value: Value::HotlineParameters { fields: &[] },
    wire: OVERSIZED_PARAMETER_WIRE,
    body_range: 20..28,
    fragment_frames: None,
};

const TRAILING_HEADER: HotlineHeader = HotlineHeader {
    flags: 0,
    is_reply: false,
    transaction_type: 0,
    transaction_id: 0,
    error_code: 0,
    total_size: 7,
    data_size: 7,
};

const TRAILING_PARAMETER_WIRE: &[u8] = &[
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 7, 0, 0, 0, 7, 0, 1, 0, 100, 0, 1, b'a', 0xff,
];

const TRAILING_PARAMETER_VECTOR: Vector = Vector {
    name: "trailing-parameter-byte",
    protocol: Protocol::Hotline,
    context: Context::Hotline(TRAILING_HEADER),
    value: Value::HotlineParameters { fields: &[] },
    wire: TRAILING_PARAMETER_WIRE,
    body_range: 20..28,
    fragment_frames: None,
};

#[test]
fn every_native_vector_obeys_input_and_output_caps_independently() {
    for case in VECTOR_CASES {
        let wire = &case.wire[case.body_range.clone()];
        for cap in 0..wire.len() {
            let input = Budgets {
                max_input_bytes: cap,
                ..BUDGETS
            };
            assert_eq!(
                decode(case, input),
                Err(NativeError::Limit {
                    resource: Resource::InputBytes,
                    requested: wire.len(),
                    limit: cap,
                }),
                "{} at input cap {cap}",
                case.name
            );
            let output = Budgets {
                max_output_bytes: cap,
                ..BUDGETS
            };
            assert!(
                matches!(
                    encode(case, output),
                    Err(NativeError::Limit { resource: Resource::OutputBytes, limit, requested })
                    if limit == cap && requested > cap
                ),
                "{} at output cap {cap}",
                case.name
            );
        }
        for cap in [wire.len(), wire.len() + 1] {
            let policy = Budgets {
                max_input_bytes: cap,
                max_output_bytes: 0,
                ..BUDGETS
            };
            assert!(
                decode(case, policy)
                    .expect("input fits")
                    .is_exact_for(wire.len())
            );
            let outbound = Budgets {
                max_input_bytes: 0,
                max_output_bytes: cap,
                ..BUDGETS
            };
            assert_eq!(encode(case, outbound).expect("output fits"), wire);
        }
    }
}

#[test]
fn parameter_encoder_checks_the_declared_extent_before_copying_fields() {
    let fields = [Field {
        tag: 100,
        value: b"ab",
    }];
    let limits = [
        (
            Budgets {
                max_fields: 0,
                ..BUDGETS
            },
            Resource::FieldCount,
            1,
        ),
        (
            Budgets {
                max_field_bytes: 1,
                ..BUDGETS
            },
            Resource::FieldBytes,
            2,
        ),
        (
            Budgets {
                max_total_bytes: 7,
                ..BUDGETS
            },
            Resource::TotalBytes,
            8,
        ),
        (
            Budgets {
                max_output_bytes: 7,
                ..BUDGETS
            },
            Resource::OutputBytes,
            8,
        ),
    ];
    for (policy, resource, requested) in limits {
        assert_eq!(
            make_parameters(&fields, header(8), policy).err(),
            Some(NativeError::Limit {
                resource,
                requested,
                limit: requested - 1
            })
        );
    }
    assert!(matches!(
        make_parameters(&fields, header(9), BUDGETS),
        Err(NativeError::WrongContext)
    ));
}

#[test]
fn empty_parameter_list_still_charges_the_count_prefix() {
    let policy = Budgets {
        max_input_bytes: 1,
        ..BUDGETS
    };
    assert_eq!(
        preflight_parameters(&[0, 0], header(2), policy),
        Err(NativeError::Limit {
            resource: Resource::InputBytes,
            requested: 2,
            limit: 1,
        })
    );
}
