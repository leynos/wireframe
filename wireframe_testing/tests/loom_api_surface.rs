//! Check that network-backed test helpers stay outside the Loom API surface.

#![cfg(loom)]
#![cfg(not(coverage))]
#![forbid(unsafe_code)]

#[test]
fn loom_build_omits_non_loom_helpers() {
    let cases = trybuild::TestCases::new();
    cases.compile_fail("tests/ui/loom_non_loom_exports.rs");
    #[cfg(feature = "runtime-benchmarks")]
    cases.compile_fail("tests/ui/pool_scenario_export.rs");
}

/// The public metric name is part of the API surface the Loom build keeps.
///
/// The preamble rejection helpers are private and gate out of a Loom build,
/// but the counter name they feed is public and unconditional. A change that
/// gated the constant with them would have been invisible here until a
/// downstream consumer failed to build.
#[test]
fn loom_build_keeps_public_preamble_metric_name() {
    assert_eq!(
        wireframe::metrics::PREAMBLE_REJECTIONS,
        "wireframe_preamble_rejections_total",
        "the Loom build must publish the preamble rejection metric name"
    );
}
