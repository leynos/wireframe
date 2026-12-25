//! Proves the native session metric name survives a build without `metrics`.
//!
//! The counter itself is emitted only under the `metrics` feature, but the
//! public constant must stay visible so a downstream consumer can name the
//! metric in every configuration.

/// A metrics-disabled build still publishes the native session metric name.
#[test]
fn native_session_metric_name_is_stable_without_metrics() {
    assert_eq!(
        wireframe::metrics::NATIVE_SESSION_TERMINATIONS,
        "wireframe_native_session_terminations_total",
        "the metrics-disabled build must publish the native session metric name"
    );
}
