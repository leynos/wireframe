//! Step definitions for typed protocol error behavioural tests.
//!
//! Each step drives the paired server stored in [`TypedProtocolErrorWorld`]
//! on its shared runtime. Parameter names must match the fixture name declared
//! in `tests/fixtures/typed_protocol_error.rs`; `rstest_bdd` resolves fixtures
//! by parameter name.

use rstest_bdd_macros::{given, then, when};
use wireframe_testing::TestResult;

use crate::fixtures::typed_protocol_error::{
    DECLARED_ERROR_ROUTE,
    TypedProtocolErrorWorld,
    UNDECLARED_ERROR_ROUTE,
};

/// Start a paired server whose protocol declares a non-unit error type.
#[given("a server whose protocol declares a typed error")]
fn given_typed_error_server(
    typed_protocol_error_world: &mut TypedProtocolErrorWorld,
) -> TestResult {
    typed_protocol_error_world.block_on(|state| Box::pin(state.start_server()))?
}

/// Request the route whose reply fails with the protocol's own error type.
#[when("the client requests the reply that raises the declared error")]
fn when_declared_error(typed_protocol_error_world: &mut TypedProtocolErrorWorld) -> TestResult {
    typed_protocol_error_world
        .block_on(|state| Box::pin(state.request_route(DECLARED_ERROR_ROUTE)))?
}

/// Request the route whose reply fails with a type the protocol lacks.
#[when("the client requests the reply that raises an undeclared error")]
fn when_undeclared_error(typed_protocol_error_world: &mut TypedProtocolErrorWorld) -> TestResult {
    typed_protocol_error_world
        .block_on(|state| Box::pin(state.request_route(UNDECLARED_ERROR_ROUTE)))?
}

/// Assert how many data frames arrived before the server disconnected.
#[then("the client receives {count:usize} data frame before the connection closes")]
fn then_frames_before_failure(
    typed_protocol_error_world: &TypedProtocolErrorWorld,
    count: usize,
) -> TestResult {
    typed_protocol_error_world.verify_frames_before_failure(count)
}

/// Assert the error hook received the typed value the reply raised.
#[then("the protocol error hook receives the declared error")]
fn then_hook_receives_declared_error(
    typed_protocol_error_world: &TypedProtocolErrorWorld,
) -> TestResult {
    typed_protocol_error_world.verify_hook_received_declared_error()
}

/// Assert the error hook never ran.
#[then("the protocol error hook receives nothing")]
fn then_hook_receives_nothing(typed_protocol_error_world: &TypedProtocolErrorWorld) -> TestResult {
    typed_protocol_error_world.verify_hook_received_nothing()
}

/// Assert the failed command reached its completion hook.
#[then("the failed command still completes")]
fn then_command_completes(typed_protocol_error_world: &TypedProtocolErrorWorld) -> TestResult {
    typed_protocol_error_world.verify_command_completed()
}

/// Stop the server and require that it drained without a fault.
#[then("the server shuts down cleanly")]
fn then_server_shuts_down(typed_protocol_error_world: &mut TypedProtocolErrorWorld) -> TestResult {
    typed_protocol_error_world.block_on(|state| Box::pin(state.shut_down_server()))?
}
