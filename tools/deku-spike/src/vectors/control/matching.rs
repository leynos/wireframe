//! Compare generated-reader values with the independent vector expectations.

use super::Decoded;
use crate::vectors::Value;

pub(super) fn matches_expected(expected: Value<'_>, decoded: &Decoded<'_>) -> bool {
    match (expected, decoded) {
        (Value::HotlineHeader(expected), Decoded::HotlineHeader(actual)) => expected == *actual,
        (Value::HotlineTaggedField { tag, value }, Decoded::HotlineTaggedField(actual)) => {
            tag == actual.tag && value == actual.value
        }
        (Value::HotlineParameters { fields }, Decoded::HotlineParameters(actual)) => {
            fields == actual.as_slice()
        }
        (expected, actual) => matches_modbus(expected, actual),
    }
}

fn matches_modbus(expected: Value<'_>, decoded: &Decoded<'_>) -> bool {
    match (expected, decoded) {
        (
            Value::ModbusReadRequest {
                function,
                start_address,
                quantity,
            },
            Decoded::ModbusReadRequest {
                function: actual_function,
                start_address: actual_start,
                quantity: actual_quantity,
            },
        ) => {
            function == *actual_function
                && start_address == *actual_start
                && quantity == *actual_quantity
        }
        (
            Value::ModbusReadResponse {
                function,
                registers,
            },
            Decoded::ModbusReadResponse {
                function: actual_function,
                registers: actual_registers,
            },
        ) => function == *actual_function && registers == actual_registers.as_slice(),
        (
            Value::ModbusException {
                function,
                exception_code,
            },
            Decoded::ModbusException {
                function: actual_function,
                exception_code: actual_exception,
            },
        ) => function == *actual_function && exception_code == *actual_exception,
        _ => false,
    }
}
