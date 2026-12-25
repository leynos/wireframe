//! Proves the native close-grace metric name survives a build without `metrics`.
//!
//! The counter itself is emitted only under the `metrics` feature, but the
//! public constant must stay visible so a downstream consumer can name the
//! metric in every configuration.

/// A metrics-disabled build still publishes the native close-grace metric name.
#[test]
fn native_close_grace_metric_name_is_stable_without_metrics() {
    assert_eq!(
        wireframe::metrics::NATIVE_CLOSE_GRACE_EXPIRIES,
        "wireframe_native_close_grace_expiries_total",
        "the metrics-disabled build must publish the native close-grace metric name"
    );
}
