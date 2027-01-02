//! Metrics for native adapter connections whose close grace expired.
//!
//! A graceful or clean close flushes and shuts down the write half within the
//! configured close grace. When that grace expires, the transport is dropped
//! with the shutdown unfinished. The counter here is the aggregate signal for
//! that degradation; it has no labels because no peer or error detail is
//! needed to see that native closes are timing out.

#[cfg(feature = "metrics")]
use metrics::counter;

/// Name of the counter tracking native close-grace expiries.
///
/// The counter has no labels.
///
/// ```plaintext
/// # HELP wireframe_native_close_grace_expiries_total Native write-half shutdowns that exceeded their close grace.
/// # TYPE wireframe_native_close_grace_expiries_total counter
/// wireframe_native_close_grace_expiries_total 2
/// ```
pub const NATIVE_CLOSE_GRACE_EXPIRIES: &str = "wireframe_native_close_grace_expiries_total";

/// Record one native write-half shutdown that exceeded its close grace.
#[cfg(feature = "metrics")]
pub(crate) fn inc_native_close_grace_expiry() {
    counter!(NATIVE_CLOSE_GRACE_EXPIRIES).increment(1);
}

/// Record one native write-half shutdown that exceeded its close grace.
///
/// This function is a no-op when the `metrics` feature is disabled.
#[cfg(not(feature = "metrics"))]
pub(crate) const fn inc_native_close_grace_expiry() {}

#[cfg(all(test, feature = "metrics", not(loom)))]
mod tests {
    //! Tests for the unlabelled native close-grace expiry counter.

    use metrics_util::debugging::{DebugValue, DebuggingRecorder};

    use super::{NATIVE_CLOSE_GRACE_EXPIRIES, inc_native_close_grace_expiry};

    #[test]
    fn a_close_grace_expiry_is_counted_without_labels() {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();

        ::metrics::with_local_recorder(&recorder, inc_native_close_grace_expiry);

        let samples = snapshotter.snapshot().into_vec();
        let [(key, _, _, value)] = samples.as_slice() else {
            panic!("expected exactly one sample, found {}", samples.len());
        };
        assert_eq!(key.key().name(), NATIVE_CLOSE_GRACE_EXPIRIES);
        assert_eq!(key.key().labels().count(), 0);
        assert!(matches!(value, DebugValue::Counter(1)));
    }
}
