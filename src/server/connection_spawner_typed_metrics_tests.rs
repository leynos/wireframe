//! Fixed-label metrics precede every typed preamble rejection callback.

use std::{
    io,
    sync::{
        Arc,
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use metrics::{SharedString, Unit};
use metrics_util::{
    CompositeKey,
    debugging::{DebugValue, DebuggingRecorder, Snapshotter},
};
use tokio::net::{TcpListener, TcpStream};

use super::typed::run_failure;
use crate::{
    preamble::PreambleRejection,
    server::{PreambleRejectionHandler, preamble_strategy::erase_rejection},
};

/// A captured counter sample and its fixed-label metric key.
type MetricSample = (CompositeKey, Option<Unit>, Option<SharedString>, DebugValue);

/// A complete expected metric destination and its fixed-label vocabulary.
struct ExpectedRejectionMetric {
    /// Counter selected for the rejection's semantic category.
    counter: &'static str,
    /// Decode failures carry a path; consumer rejections do not.
    path: Option<&'static str>,
    /// Framework-owned reason label, independent of consumer values.
    reason: &'static str,
}

/// Shared destination for every consumer-defined rejection value.
const CONSUMER_REJECTION_METRIC: ExpectedRejectionMetric = ExpectedRejectionMetric {
    counter: crate::metrics::PREAMBLE_REJECTIONS,
    path: None,
    reason: "decoder_rejection",
};

/// Every callback records the counter deltas visible when it begins.
type CallbackSamples = Arc<Mutex<Vec<Vec<MetricSample>>>>;

/// Retain both ends of a private connection for direct handler invocation.
async fn connected_streams() -> io::Result<(TcpStream, TcpStream)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let client = TcpStream::connect(listener.local_addr()?).await?;
    let (stream, _) = listener.accept().await?;
    Ok((client, stream))
}

/// Capture metrics on callback entry without holding a lock across an await.
fn observing_handler(
    snapshotter: Snapshotter,
    observations: CallbackSamples,
) -> PreambleRejectionHandler<&'static str> {
    Arc::new(move |_, _| {
        // Snapshotter drains counters. Retain each delta for the final totals
        // rather than expecting later snapshots to remain cumulative.
        let samples = snapshotter.snapshot().into_vec();
        let recorded = observations
            .lock()
            .map_err(|_| io::Error::other("callback observations lock poisoned"))
            .map(|mut captured| captured.push(samples));
        Box::pin(async move { recorded })
    })
}

/// Supply every typed variant and two different consumer values.
fn typed_failures() -> [PreambleRejection<&'static str>; 8] {
    [
        PreambleRejection::Rejected("consumer-value-one"),
        PreambleRejection::Rejected("consumer-value-two"),
        PreambleRejection::LimitExceeded { decode_error: None },
        PreambleRejection::LimitExceeded {
            decode_error: Some(bincode::error::DecodeError::LimitExceeded),
        },
        PreambleRejection::Malformed(bincode::error::DecodeError::Other("bad")),
        PreambleRejection::TimedOut,
        PreambleRejection::Io {
            error: io::ErrorKind::UnexpectedEof.into(),
            additional: 1,
        },
        PreambleRejection::InvalidDecoderOutput {
            consumed: 2,
            available: 1,
        },
    ]
}

/// Return a counter delta, ignoring other metric kinds.
const fn counter_value(sample: &MetricSample) -> u64 {
    match &sample.3 {
        DebugValue::Counter(count) => *count,
        _ => 0,
    }
}

/// Find a label without making consumer values part of a series name.
fn has_label(key: &CompositeKey, name: &str, value: &str) -> bool {
    key.key()
        .labels()
        .any(|label| label.key() == name && label.value() == value)
}

/// Match a counter destination and its complete fixed-label contract.
fn matches_rejection(sample: &MetricSample, expected: &ExpectedRejectionMetric) -> bool {
    let (key, ..) = sample;
    key.key().name() == expected.counter
        && key.key().labels().count() == 1 + usize::from(expected.path.is_some())
        && expected
            .path
            .is_none_or(|value| has_label(key, "path", value))
        && has_label(key, "reason", expected.reason)
}

/// Sum recorded callback deltas for one framework-selected counter and reason.
fn reason_total(observations: &[Vec<MetricSample>], expected: &ExpectedRejectionMetric) -> u64 {
    observations
        .iter()
        .flatten()
        .filter(|sample| matches_rejection(sample, expected))
        .map(counter_value)
        .sum()
}

#[tokio::test]
async fn typed_rejection_metrics_use_fixed_labels_and_precede_the_callback() {
    let (client, mut stream) = connected_streams().await.expect("connect test peers");
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let observations = Arc::new(Mutex::new(Vec::new()));
    let handler = observing_handler(snapshotter.clone(), Arc::clone(&observations));
    ::metrics::with_local_recorder(&recorder, || {
        for failure in typed_failures() {
            let erased = erase_rejection(failure, Arc::clone(&handler));
            futures::executor::block_on(run_failure(erased.as_ref(), &mut stream, None));
        }
    });
    let captured = observations.lock().expect("read callback observations");
    assert_eq!(
        captured.len(),
        8,
        "invoke exactly one handler for each failure"
    );
    for samples in captured.iter() {
        assert_eq!(
            samples.iter().map(counter_value).sum::<u64>(),
            1,
            "each callback must observe its rejection metric before it runs"
        );
    }
    assert_eq!(
        snapshotter.snapshot().into_vec().len(),
        3,
        "consumer values must not create metric series"
    );
    for (expected, count) in [
        (CONSUMER_REJECTION_METRIC, 2),
        (
            ExpectedRejectionMetric {
                counter: crate::metrics::DECODE_REJECTIONS,
                path: Some("preamble"),
                reason: "limit_exceeded",
            },
            2,
        ),
        (
            ExpectedRejectionMetric {
                counter: crate::metrics::DECODE_REJECTIONS,
                path: Some("preamble"),
                reason: "decode_error",
            },
            4,
        ),
    ] {
        assert_eq!(
            reason_total(&captured, &expected),
            count,
            "classify typed rejections with the fixed label {}",
            expected.reason,
        );
    }
    drop(client);
}

#[tokio::test]
async fn abandoning_the_reply_future_keeps_the_observed_rejection_metric() {
    let (client, mut stream) = connected_streams().await.expect("connect test peers");
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&calls);
    let handler: PreambleRejectionHandler<u8> = Arc::new(move |_, _| {
        observed.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    });
    let rejection = erase_rejection(PreambleRejection::Rejected(7), handler);
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    ::metrics::with_local_recorder(&recorder, || {
        drop(run_failure(rejection.as_ref(), &mut stream, None));
    });
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "shutdown may abandon a reply before its first poll"
    );
    assert!(
        snapshotter.snapshot().into_vec().iter().any(|sample| {
            matches_rejection(sample, &CONSUMER_REJECTION_METRIC) && counter_value(sample) == 1
        }),
        "retain the rejection metric when its callback future is dropped"
    );
    drop(client);
}
