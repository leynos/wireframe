//! Tests for server configuration utilities.
//!
//! This module exercises the `WireframeServer` builder, covering worker counts,
//! binding behaviour, preamble handling, handler registration, and method
//! chaining. Fixtures from `test_util` provide shared setup and parameterized
//! cases via `rstest`.

mod tests_backoff;
mod tests_basic;
mod tests_binding;
mod tests_integration;
mod tests_preamble;
mod tests_typed_preamble;

/// Selects which legacy preamble callback a parameterized test exercises.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreambleHandlerKind {
    Success,
    Failure,
}
