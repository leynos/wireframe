//! Compile-time contracts for the caller-supplied connector.
//!
//! The pass fixture pins the retained pair helpers' inferred type and accepts
//! a borrowed, non-`Send` client with a move-only connector. The compile-fail
//! fixture rejects an already-bound server at the typestate boundary.

#![cfg(not(coverage))]
#![forbid(unsafe_code)]

/// Run the connector's pass and compile-fail fixtures.
#[test]
fn connector_contracts() {
    let cases = trybuild::TestCases::new();
    cases.pass("tests/ui/connector_ui_accepts.rs");
    #[cfg(all(feature = "runtime-benchmarks", not(loom)))]
    cases.pass("tests/ui/pool_scenario_export.rs");
    cases.compile_fail("tests/ui/connector_ui_rejects_bound.rs");
}
