//! Metrics for message assemblies evicted because they outlived their expiry.
//!
//! An expired assembly is otherwise silent: a buffered partial is dropped, and
//! a streaming one fails only the handler waiting on it. The counter makes a
//! stalled or slow peer visible to operators, and lets a consumer verify the
//! expiry it configured.

#[cfg(feature = "metrics")]
use metrics::counter;

/// Name of the counter tracking expired message assemblies by kind.
///
/// The `kind` label uses a fixed vocabulary, so peer input cannot create new
/// series.
///
/// ```plaintext
/// # HELP wireframe_message_assemblies_expired_total Message assemblies evicted at their expiry.
/// # TYPE wireframe_message_assemblies_expired_total counter
/// wireframe_message_assemblies_expired_total{kind="buffered"} 3
/// wireframe_message_assemblies_expired_total{kind="streaming"} 1
/// ```
pub const MESSAGE_ASSEMBLIES_EXPIRED: &str = "wireframe_message_assemblies_expired_total";

/// How an expired assembly was holding its message.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ExpiredAssemblyKind {
    /// The partial message was buffered for a buffered route.
    Buffered,
    /// The partial message was being delivered to a streaming handler.
    Streaming,
}

impl ExpiredAssemblyKind {
    /// Return the stable metric label for this kind.
    #[cfg(feature = "metrics")]
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Buffered => "buffered",
            Self::Streaming => "streaming",
        }
    }
}

/// Record `count` assemblies of one kind evicted at their expiry.
///
/// A zero count records nothing, so an idle purge creates no series.
#[cfg(feature = "metrics")]
pub(crate) fn add_expired_assemblies(kind: ExpiredAssemblyKind, count: usize) {
    if count == 0 {
        return;
    }
    let expired = u64::try_from(count).unwrap_or(u64::MAX);
    counter!(MESSAGE_ASSEMBLIES_EXPIRED, "kind" => kind.as_str()).increment(expired);
}

/// Record `count` assemblies of one kind evicted at their expiry.
///
/// This function is a no-op when the `metrics` feature is disabled.
#[cfg(not(feature = "metrics"))]
pub(crate) fn add_expired_assemblies(_kind: ExpiredAssemblyKind, _count: usize) {}

#[cfg(all(test, feature = "metrics", not(loom)))]
mod tests {
    //! Tests for the expired-assembly counter.

    use metrics_util::debugging::{DebugValue, DebuggingRecorder};
    use rstest::rstest;

    use super::{ExpiredAssemblyKind, MESSAGE_ASSEMBLIES_EXPIRED, add_expired_assemblies};

    #[rstest]
    #[case::buffered(ExpiredAssemblyKind::Buffered, "buffered")]
    #[case::streaming(ExpiredAssemblyKind::Streaming, "streaming")]
    fn expiries_are_counted_under_a_fixed_kind_label(
        #[case] kind: ExpiredAssemblyKind,
        #[case] label: &str,
    ) {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();

        ::metrics::with_local_recorder(&recorder, || add_expired_assemblies(kind, 3));

        let samples = snapshotter.snapshot().into_vec();
        assert_eq!(samples.len(), 1, "one series expected, got {samples:?}");
        assert!(
            samples.iter().any(|(key, _, _, value)| {
                let mut labels = key.key().labels();
                key.key().name() == MESSAGE_ASSEMBLIES_EXPIRED
                    && labels
                        .next()
                        .is_some_and(|found| found.key() == "kind" && found.value() == label)
                    && labels.next().is_none()
                    && matches!(value, DebugValue::Counter(count) if *count == 3)
            }),
            "expected three {label} expiries, got {samples:?}",
        );
    }

    #[test]
    fn an_idle_purge_creates_no_series() {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();

        ::metrics::with_local_recorder(&recorder, || {
            add_expired_assemblies(ExpiredAssemblyKind::Buffered, 0);
        });

        let samples = snapshotter.snapshot().into_vec();
        assert!(samples.is_empty(), "no series expected, got {samples:?}");
    }
}
