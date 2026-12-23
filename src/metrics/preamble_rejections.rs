//! Metrics for semantic preamble rejections selected by consumer policy.
//!
//! A typed decoder or a post-decode success callback can decline a peer.
//! These policy decisions use their own counter so operators can distinguish
//! them from malformed encoding and transport failures recorded through
//! [`super::decode_rejections`]. The server chooses only fixed reason labels.

#[cfg(all(feature = "metrics", not(loom)))]
use metrics::counter;

/// Name of the counter tracking semantic preamble rejections by reason.
///
/// The `reason` label uses a fixed vocabulary, so peer input cannot create new
/// series.
///
/// ```plaintext
/// # HELP wireframe_preamble_rejections_total Semantic preamble rejections by reason.
/// # TYPE wireframe_preamble_rejections_total counter
/// wireframe_preamble_rejections_total{reason="success_handler_error"} 1
/// ```
pub const PREAMBLE_REJECTIONS: &str = "wireframe_preamble_rejections_total";

/// Bounded consumer-policy reasons for rejecting a connection preamble.
#[cfg(not(loom))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PreambleRejectionReason {
    /// The success callback returned an error, so the connection failed closed
    /// before application dispatch.
    SuccessHandlerError,
    /// A typed decoder returned a consumer-defined rejection reason.
    DecoderRejection,
}

#[cfg(not(loom))]
impl PreambleRejectionReason {
    /// Return the stable metric label for this rejection reason.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::SuccessHandlerError => "success_handler_error",
            Self::DecoderRejection => "decoder_rejection",
        }
    }
}

/// Record a semantic preamble rejection using a fixed reason label.
#[cfg(all(feature = "metrics", not(loom)))]
pub(crate) fn inc_preamble_rejection(reason: PreambleRejectionReason) {
    counter!(PREAMBLE_REJECTIONS, "reason" => reason.as_str()).increment(1);
}

/// Record a semantic preamble rejection using a fixed reason label.
///
/// This function is a no-op when the `metrics` feature is disabled.
#[cfg(all(not(feature = "metrics"), not(loom)))]
pub(crate) fn inc_preamble_rejection(_reason: PreambleRejectionReason) {}

#[cfg(all(test, feature = "metrics", not(loom)))]
mod tests {
    //! Tests for the semantic preamble rejection metric.

    use metrics_util::{
        CompositeKey,
        debugging::{DebugValue, DebuggingRecorder},
    };

    use super::{PREAMBLE_REJECTIONS, PreambleRejectionReason, inc_preamble_rejection};

    /// Report whether a metric sample carries an exact label key/value pair.
    fn has_label(key: &CompositeKey, expected_key: &str, expected_value: &str) -> bool {
        key.key()
            .labels()
            .any(|label| label.key() == expected_key && label.value() == expected_value)
    }

    /// Consumer-policy rejections carry only the fixed `reason` label.
    #[rstest::rstest]
    #[case(PreambleRejectionReason::SuccessHandlerError, "success_handler_error")]
    #[case(PreambleRejectionReason::DecoderRejection, "decoder_rejection")]
    fn preamble_rejections_use_fixed_reason_label(
        #[case] reason: PreambleRejectionReason,
        #[case] expected_label: &str,
    ) {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();

        ::metrics::with_local_recorder(&recorder, || {
            inc_preamble_rejection(reason);
        });

        let samples = snapshotter.snapshot().into_vec();
        assert_eq!(samples.len(), 1, "samples.len() should equal 1");
        assert!(
            samples.iter().any(|(key, _, _, value)| {
                key.key().name() == PREAMBLE_REJECTIONS
                    && key.key().labels().count() == 1
                    && has_label(key, "reason", expected_label)
                    && matches!(value, DebugValue::Counter(count) if *count == 1)
            }),
            "expected one semantic rejection sample, got {samples:?}",
        );
    }
}
