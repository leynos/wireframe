//! Metric regressions for rejected server connection preambles.
//!
//! The tests exercise the preamble success and failure paths in
//! `src/server/connection_spawner.rs`. They check that budget rejections and
//! handler errors increment the preamble rejection counter, whether the
//! rejecting handler is the legacy callback or the outcome callback.

use std::{io, sync::Arc};

use metrics_util::debugging::{DebugValue, DebuggingRecorder};
use rstest::rstest;
use tokio::net::{TcpListener, TcpStream};

use super::{PreambleSuccessSlot, preamble_failure::run_preamble_failure, run_preamble_success};
use crate::server::PreambleFailure;

#[tokio::test]
async fn preamble_budget_rejections_are_counted_when_handler_succeeds() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind test listener");
    let addr = listener.local_addr().expect("read test listener address");
    let client = TcpStream::connect(addr).await.expect("connect test client");
    let (mut stream, _) = listener.accept().await.expect("accept test client");
    let handler: PreambleFailure = Arc::new(|_, _| Box::pin(async { Ok(()) }));
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let errors = [
        bincode::error::DecodeError::LimitExceeded,
        bincode::error::DecodeError::Other(crate::preamble::PREAMBLE_TOO_LONG_ERROR),
    ];

    ::metrics::with_local_recorder(&recorder, || {
        for error in errors {
            futures::executor::block_on(run_preamble_failure(
                Some(&handler),
                error,
                &mut stream,
                None,
            ));
        }
    });

    let metric_samples = snapshotter.snapshot().into_vec();
    assert!(
        metric_samples.iter().any(|(key, _, _, value)| {
            key.key().name() == crate::metrics::DECODE_REJECTIONS
                && key
                    .key()
                    .labels()
                    .any(|label| label.key() == "path" && label.value() == "preamble")
                && key
                    .key()
                    .labels()
                    .any(|label| label.key() == "reason" && label.value() == "limit_exceeded")
                && matches!(value, DebugValue::Counter(count) if *count == 2)
        }),
        "assertion failed: metric_samples.iter().any(|(key, _, _, value)| {{ key.key().name() == \
         crate::metrics::DECODE_REJECTIONS && key .key() .labels() .any(|label| label.key() == \
         \"path\" && label.value() == \"preamble\") && key .key() .labels() .any(|label| \
         label.key() == \"reason\" && label.value() == \"limit_exceeded\") && matches!(value, \
         DebugValue::Counter(count) if *count == 2) }})"
    );
    drop(client);
}

/// Which success slot form rejects the connection.
#[derive(Clone, Copy, Debug)]
enum RejectionSlot {
    /// The legacy `io::Result<()>` callback.
    Legacy,
    /// The outcome-returning callback.
    Outcome,
}

/// Build a success slot that rejects every connection.
fn rejecting_slot(slot: RejectionSlot) -> PreambleSuccessSlot<()> {
    match slot {
        RejectionSlot::Legacy => PreambleSuccessSlot::Legacy(Arc::new(|_preamble, _stream| {
            Box::pin(async { Err::<(), io::Error>(io::Error::other("rejected")) })
        })),
        RejectionSlot::Outcome => PreambleSuccessSlot::Outcome(Arc::new(|_preamble, _stream| {
            Box::pin(async {
                Err::<crate::server::PreambleOutcome, io::Error>(io::Error::other("rejected"))
            })
        })),
    }
}

/// A success-handler error increments the post-decode rejection counter.
#[rstest]
#[case::legacy(RejectionSlot::Legacy)]
#[case::outcome(RejectionSlot::Outcome)]
#[tokio::test]
async fn success_handler_errors_are_counted_as_preamble_rejections(#[case] slot: RejectionSlot) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind test listener");
    let addr = listener.local_addr().expect("read test listener address");
    let client = TcpStream::connect(addr).await.expect("connect test client");
    let (mut stream, _) = listener.accept().await.expect("accept test client");
    let handler = rejecting_slot(slot);
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();

    let result = ::metrics::with_local_recorder(&recorder, || {
        futures::executor::block_on(run_preamble_success(Some(&handler), &(), &mut stream, None))
    });
    assert!(result.is_err(), "a failing success handler must reject");

    let metric_samples = snapshotter.snapshot().into_vec();
    assert!(
        metric_samples.iter().any(|(key, _, _, value)| {
            key.key().name() == crate::metrics::PREAMBLE_REJECTIONS
                && key.key().labels().any(|label| {
                    label.key() == "reason" && label.value() == "success_handler_error"
                })
                && matches!(value, DebugValue::Counter(count) if *count == 1)
        }),
        "assertion failed: the rejecting handler must increment the rejection counter"
    );
    drop(client);
}
