//! Bounded throughput, latency, settlement and failure metrics for native sessions.
//!
//! Each error class that closes a native connection increments the counter
//! under a fixed `error_class` label. Malformed peer input, adapter and
//! contract failures, resource exhaustion and transport failures therefore
//! have separate series, and neither error text nor connection identifiers
//! become labels.

#[cfg(feature = "metrics")]
use metrics::counter;

use crate::adapter::error::NativeSessionErrorClass;

/// Name of the counter tracking native sessions that ended on a session error.
///
/// The `error_class` label is always `"malformed"`, `"adapter"`, `"contract"`,
/// `"resource_exhausted"` or `"transport"`. Clean end of stream, graceful and
/// immediate closes, and cancellation increment no series.
///
/// ```plaintext
/// # HELP wireframe_native_session_terminations_total Native sessions ended by a session error.
/// # TYPE wireframe_native_session_terminations_total counter
/// wireframe_native_session_terminations_total{error_class="malformed"} 2
/// ```
pub const NATIVE_SESSION_TERMINATIONS: &str = "wireframe_native_session_terminations_total";

/// Record one native session ended by a session error with its bounded class.
#[cfg(feature = "metrics")]
pub(crate) fn inc_native_session_termination(class: NativeSessionErrorClass) {
    counter!(NATIVE_SESSION_TERMINATIONS, "error_class" => class.label()).increment(1);
}

/// Record one native session ended by a session error with its bounded class.
///
/// This function is a no-op when the `metrics` feature is disabled.
#[cfg(not(feature = "metrics"))]
pub(crate) const fn inc_native_session_termination(_class: NativeSessionErrorClass) {}

/// Count a session once the adapter has opened successfully.
#[cfg(feature = "metrics")]
pub(crate) fn accepted() { counter!("wireframe_native_sessions_accepted_total").increment(1); }

/// Time a handler call independently of adapter completion and transport I/O.
#[cfg(feature = "metrics")]
pub(crate) fn dispatched() -> std::time::Instant {
    counter!("wireframe_native_operations_dispatched_total").increment(1);
    std::time::Instant::now()
}

/// Cancelled or panicking calls produce no latency sample.
#[cfg(feature = "metrics")]
pub(crate) fn handler_returned(start: std::time::Instant) {
    metrics::histogram!("wireframe_native_handler_duration_seconds").record(start.elapsed());
}

/// Settlement happens at ledger removal, before any adapter callback.
#[cfg(feature = "metrics")]
pub(crate) fn settled(cause: Option<crate::adapter::AbandonCause>, count: usize) {
    use crate::adapter::AbandonCause;
    let outcome = match cause {
        None => "completed",
        Some(AbandonCause::Closed) => "closed",
        Some(AbandonCause::Cancelled) => "cancelled",
        Some(AbandonCause::ProcessingPanicked) => "processing_panicked",
    };
    counter!("wireframe_native_operations_settled_total", "outcome" => outcome)
        .increment(u64::try_from(count).unwrap_or(u64::MAX));
}

/// Keep the existing termination series stable while identifying which
/// resource (including pending capacity) or contract caused a refusal.
#[cfg(feature = "metrics")]
pub(crate) fn refusal(class: NativeSessionErrorClass, detail: &'static str) {
    counter!("wireframe_native_session_error_details_total",
        "error_class" => class.label(), "detail" => detail)
    .increment(1);
}

#[cfg(all(test, feature = "metrics", not(loom)))]
mod tests {
    //! Tests for the bounded native-session termination metric label.

    use metrics_util::debugging::{DebugValue, DebuggingRecorder};
    use rstest::rstest;

    use super::{NATIVE_SESSION_TERMINATIONS, inc_native_session_termination};
    use crate::adapter::{AbandonCause, error::NativeSessionErrorClass};

    /// Drained tickets retain the cause even when no adapter callback runs.
    #[rstest]
    #[case(AbandonCause::Closed, "closed")]
    #[case(AbandonCause::Cancelled, "cancelled")]
    #[case(AbandonCause::ProcessingPanicked, "processing_panicked")]
    fn drain_counts_every_settled_ticket(#[case] cause: AbandonCause, #[case] outcome: &str) {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        ::metrics::with_local_recorder(&recorder, || super::settled(Some(cause), 2));
        let samples = snapshotter.snapshot().into_vec();
        let [(key, _, _, value)] = samples.as_slice() else {
            panic!("expected exactly one settlement series");
        };
        assert_eq!(
            key.key().name(),
            "wireframe_native_operations_settled_total"
        );
        let labels: Vec<_> = key
            .key()
            .labels()
            .map(|entry| (entry.key(), entry.value()))
            .collect();
        assert_eq!(labels, vec![("outcome", outcome)]);
        assert!(
            matches!(value, DebugValue::Counter(2)),
            "one count per ticket"
        );
    }

    #[rstest]
    #[case::malformed(NativeSessionErrorClass::Malformed, "malformed")]
    #[case::adapter(NativeSessionErrorClass::Adapter, "adapter")]
    #[case::contract(NativeSessionErrorClass::Contract, "contract")]
    #[case::resource_exhausted(NativeSessionErrorClass::ResourceExhausted, "resource_exhausted")]
    #[case::transport(NativeSessionErrorClass::Transport, "transport")]
    fn a_termination_is_counted_under_its_error_class(
        #[case] class: NativeSessionErrorClass,
        #[case] label: &str,
    ) {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();

        ::metrics::with_local_recorder(&recorder, || inc_native_session_termination(class));

        let samples = snapshotter.snapshot().into_vec();
        let [(key, _, _, value)] = samples.as_slice() else {
            panic!("expected exactly one sample, found {}", samples.len());
        };
        assert_eq!(key.key().name(), NATIVE_SESSION_TERMINATIONS);
        let labels: Vec<_> = key
            .key()
            .labels()
            .map(|entry| (entry.key(), entry.value()))
            .collect();
        assert_eq!(labels, vec![("error_class", label)]);
        assert!(matches!(value, DebugValue::Counter(1)));
    }
}
