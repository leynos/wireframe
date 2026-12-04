//! Scenario tests for typed protocol errors reaching the error hook.

use rstest_bdd_macros::scenario;

use crate::fixtures::typed_protocol_error::*;

#[scenario(
    path = "tests/features/typed_protocol_error.feature",
    name = "A streamed reply raises the declared error type"
)]
fn declared_error_reaches_the_hook(typed_protocol_error_world: TypedProtocolErrorWorld) {
    let _ = typed_protocol_error_world;
}

#[scenario(
    path = "tests/features/typed_protocol_error.feature",
    name = "A streamed reply raises an undeclared error type"
)]
fn undeclared_error_skips_the_hook(typed_protocol_error_world: TypedProtocolErrorWorld) {
    let _ = typed_protocol_error_world;
}
