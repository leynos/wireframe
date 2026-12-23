//! Proves the preamble metric name survives a build without `metrics`.
//!
//! The workspace's own tests cannot make this check: `wireframe_testing`
//! enables `wireframe`'s default features for every root-package test, so the
//! metric helpers are always compiled there. This consumer depends on
//! `wireframe` with `metrics` off, which is where a constant accidentally
//! gated behind the feature would disappear.
//!
//! Only the constant is read. The client and server modules are deliberately
//! not imported: neither is part of what a metrics-disabled build promises,
//! and importing one would test a different surface.

/// A metrics-disabled build still publishes the preamble rejection counter.
#[test]
fn preamble_rejection_metric_name_is_stable_without_metrics() {
    assert_eq!(
        wireframe::metrics::PREAMBLE_REJECTIONS,
        "wireframe_preamble_rejections_total",
        "the metrics-disabled build must publish the preamble rejection metric name"
    );
}
