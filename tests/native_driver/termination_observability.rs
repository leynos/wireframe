//! Observability of native sessions that end on a session error.
//!
//! A session error closes the connection. Operators need to see why without
//! parsing error text, so the driver records a bounded `error_class` label in
//! both `wireframe_native_session_terminations_total` and the termination
//! warning. Clean close and cancellation must not move the counter. Generation
//! exhaustion is refused before the adapter opens and is recorded as
//! `resource_exhausted`.
use std::sync::{Arc, atomic::AtomicUsize};

use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};
use tracing_test::traced_test;
use wireframe::{adapter::NativeApp, metrics::NATIVE_SESSION_TERMINATIONS};

use super::support::{
    LineFraming,
    Recorder,
    TestAdapter,
    TestHandler,
    TestLent,
    TestResult,
    duplex,
    names_error_class,
    prepare,
    write_line,
    write_raw,
};

/// A generation source that reports the process-wide space exhausted.
fn exhausted_generation() -> Option<u64> { None }

/// Result type naming an owned connection pair.
type ConnectionResult = Result<
    (
        tokio::io::DuplexStream,
        tokio::task::JoinHandle<std::io::Result<()>>,
    ),
    Box<dyn std::error::Error + Send + Sync>,
>;

/// Bounded `error_class` label vocabulary shared by counters and warnings.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ErrorClass {
    /// Peer input the decoder rejected.
    Malformed,
    /// Adapter or encoder failure.
    Adapter,
    /// Adapter contract violation.
    Contract,
    /// A driver or ledger resource limit.
    ResourceExhausted,
    /// Transport read or write failure.
    Transport,
}

impl ErrorClass {
    /// Return the stable label recorded in metrics and logs.
    const fn label(self) -> &'static str {
        match self {
            Self::Malformed => "malformed",
            Self::Adapter => "adapter",
            Self::Contract => "contract",
            Self::ResourceExhausted => "resource_exhausted",
            Self::Transport => "transport",
        }
    }
}

/// One expected `(error_class, count)` pair.
type ExpectedCount = (ErrorClass, u64);

/// Start one connection with the shared test adapter and framing.
async fn start_connection(framing: LineFraming) -> ConnectionResult {
    let recorder = Recorder::default();
    let adapter = TestAdapter::new(recorder.clone(), Arc::new(AtomicUsize::new(0)));
    let handler = TestHandler::new(recorder);
    let prepared = prepare(NativeApp::new(adapter, framing, handler)).await?;
    let (client, server) = duplex();
    let task = tokio::spawn(async move { prepared.handle_connection_result(server).await });
    Ok((client, task))
}

/// Snapshot the recorder once as `(error_class label, count)` pairs.
fn termination_counts(snapshotter: &Snapshotter) -> Vec<(String, u64)> {
    snapshotter
        .snapshot()
        .into_vec()
        .into_iter()
        .filter(|(key, _, _, value)| {
            key.key().name() == NATIVE_SESSION_TERMINATIONS
                && matches!(value, DebugValue::Counter(_))
        })
        .filter_map(|(key, _, _, value)| {
            let class = key
                .key()
                .labels()
                .find(|label| label.key() == "error_class")?
                .value()
                .to_owned();
            match value {
                DebugValue::Counter(count) => Some((class, count)),
                _ => None,
            }
        })
        .collect()
}

/// Sum every series recorded for `class`.
fn count_for(counts: &[(String, u64)], class: ErrorClass) -> u64 {
    let label = class.label();
    counts
        .iter()
        .filter(|(recorded, _)| recorded == label)
        .map(|(_, count)| *count)
        .sum()
}

/// Require each expected class count and return the first mismatch.
fn check_counts(counts: &[(String, u64)], expected: &[ExpectedCount]) -> TestResult {
    for &(class, wanted) in expected {
        let actual = count_for(counts, class);
        if actual != wanted {
            return Err(format!(
                "error_class={} should count {wanted}, got {actual}",
                class.label()
            )
            .into());
        }
    }
    Ok(())
}

/// Whether `lines` includes the termination warning for `class`.
fn warns_with_class(lines: &[&str], class: ErrorClass) -> bool {
    lines.iter().any(|line| {
        line.contains(" WARN ")
            && line.contains("native connection terminated with a session error")
            && names_error_class(line, class.label())
    })
}

/// Assert the termination warning for `class` was logged.
fn assert_warns_with_class(lines: &[&str], class: ErrorClass) -> Result<(), String> {
    if warns_with_class(lines, class) {
        Ok(())
    } else {
        Err(format!(
            "no warning named error_class={}: {lines:?}",
            class.label()
        ))
    }
}

/// Error result type shared by the helpers below.
type TestError = Box<dyn std::error::Error + Send + Sync>;

/// Build a metrics recorder and snapshotter for one test.
fn metrics_recorder() -> (DebuggingRecorder, Snapshotter) {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    (recorder, snapshotter)
}

/// Build the single-threaded runtime used by a synchronous test.
fn current_thread_runtime() -> Result<tokio::runtime::Runtime, TestError> {
    Ok(tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?)
}

/// Drive one connection whose pending table cannot be created.
fn run_exhausted_connection(events: &Recorder) -> TestResult {
    let teardown_events = events.clone();
    let adapter = TestAdapter::new(events.clone(), Arc::new(AtomicUsize::new(0)));
    let handler = TestHandler::new(events.clone());
    let app = NativeApp::new(adapter, LineFraming::default(), handler)
        .with_generation_source(exhausted_generation)
        .on_connection_setup(|| async { TestLent { label: "lent" } })?
        .on_connection_teardown(move |_lent: TestLent| {
            let log = teardown_events.clone();
            async move {
                log.push("teardown:ran");
            }
        })?;
    let runtime = current_thread_runtime()?;
    runtime.block_on(async {
        let prepared = prepare(app).await?;
        let (client, server) = duplex();
        drop(client);
        let result = prepared.handle_connection_result(server).await;
        match result {
            Ok(()) => Err("generation exhaustion must fail the connection".into()),
            Err(error) if error.to_string().contains("session generations") => {
                Ok::<(), TestError>(())
            }
            Err(error) => Err(format!("unexpected error: {error}").into()),
        }
    })
}

/// Malformed input and a contract violation are counted under their classes.
#[test]
fn session_errors_are_counted_under_their_bounded_classes() -> TestResult {
    let (recorder, snapshotter) = metrics_recorder();
    let runtime = current_thread_runtime()?;
    let _recorder = ::metrics::set_default_local_recorder(&recorder);
    runtime.block_on(async {
        let (mut malformed_client, malformed_task) =
            start_connection(LineFraming::default()).await?;
        write_raw(&mut malformed_client, b"!\n").await?;
        let malformed_result = malformed_task
            .await
            .map_err(|_| "malformed connection task failed")?;
        if malformed_result.is_ok() {
            return Err("malformed input must end the connection".into());
        }

        let (mut contract_client, contract_task) = start_connection(LineFraming::default()).await?;
        write_line(&mut contract_client, b"Apayload").await?;
        let contract_result = contract_task
            .await
            .map_err(|_| "contract connection task failed")?;
        if contract_result.is_ok() {
            return Err("a contract violation must end the connection".into());
        }

        let (client, clean_task) = start_connection(LineFraming::default()).await?;
        drop(client);
        clean_task
            .await
            .map_err(|_| "clean connection task failed")??;
        Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
    })?;

    let counts = termination_counts(&snapshotter);
    check_counts(
        &counts,
        &[
            (ErrorClass::Malformed, 1),
            (ErrorClass::Contract, 1),
            (ErrorClass::Adapter, 0),
            (ErrorClass::ResourceExhausted, 0),
            (ErrorClass::Transport, 0),
        ],
    )
}

/// The termination warning carries a stable `error_class` field.
#[traced_test]
#[tokio::test]
async fn a_session_error_warns_with_its_error_class() -> TestResult {
    let (mut client, task) = start_connection(LineFraming::default()).await?;
    write_raw(&mut client, b"!\n").await?;
    let result = task.await.map_err(|_| "connection task failed")?;
    if result.is_ok() {
        return Err("malformed input must end the connection".into());
    }
    logs_assert(|lines: &[&str]| assert_warns_with_class(lines, ErrorClass::Malformed));
    Ok(())
}

/// An exhausted generation source fails closed before the adapter opens,
/// counts one `resource_exhausted` termination under its class, emits the
/// matching warning, and still runs teardown.
#[traced_test]
#[test]
fn generation_exhaustion_is_counted_and_refused_before_open() -> TestResult {
    let (recorder, snapshotter) = metrics_recorder();
    let _recorder = ::metrics::set_default_local_recorder(&recorder);
    let events = Recorder::default();
    run_exhausted_connection(&events)?;
    if events.has("open:") {
        return Err(format!("adapter must not open: {:?}", events.snapshot()).into());
    }
    if !events.has("teardown:ran") {
        return Err(format!("teardown did not run: {:?}", events.snapshot()).into());
    }
    let counts = termination_counts(&snapshotter);
    check_counts(
        &counts,
        &[
            (ErrorClass::ResourceExhausted, 1),
            (ErrorClass::Malformed, 0),
            (ErrorClass::Adapter, 0),
            (ErrorClass::Contract, 0),
            (ErrorClass::Transport, 0),
        ],
    )?;
    logs_assert(|lines: &[&str]| assert_warns_with_class(lines, ErrorClass::ResourceExhausted));
    Ok(())
}

/// Counter name and its complete ordered set of bounded labels.
type CounterExpectation<'a> = (&'a str, &'a [(&'a str, &'a str)]);

fn labels_match(key: &::metrics::Key, expected: &[(&str, &str)]) -> bool {
    key.labels()
        .map(|label| (label.key(), label.value()))
        .eq(expected.iter().copied())
}

/// An overflow settles the reserved ticket as closed without dispatching
/// another handler. All series use only the documented label sets.
#[test]
fn throughput_and_pending_refusals_are_counted() -> TestResult {
    let (recorder, snapshotter) = metrics_recorder();
    let runtime = current_thread_runtime()?;
    ::metrics::with_local_recorder(&recorder, || {
        runtime.block_on(super::peer_log_safety::drive_refusal("B2"))
    })?;
    let samples = snapshotter.snapshot().into_vec();
    let settled = "wireframe_native_operations_settled_total";
    let details = [
        ("error_class", "resource_exhausted"),
        ("detail", "pending_operations"),
    ];
    let counters: &[CounterExpectation<'_>] = &[
        ("wireframe_native_sessions_accepted_total", &[]),
        ("wireframe_native_operations_dispatched_total", &[]),
        (settled, &[("outcome", "completed")]),
        (settled, &[("outcome", "closed")]),
        ("wireframe_native_session_error_details_total", &details),
    ];
    for &(name, labels) in counters {
        let found = samples.iter().any(|(key, _, _, value)| {
            key.key().name() == name
                && matches!(value, DebugValue::Counter(1))
                && labels_match(key.key(), labels)
        });
        if !found {
            return Err(format!("missing counter {name} with {labels:?}").into());
        }
    }
    let timed = samples
        .iter()
        .any(|(key, _, _, value)| is_single_duration(key.key(), value));
    if !timed {
        return Err("expected one handler latency sample".into());
    }
    Ok(())
}

fn is_single_duration(key: &::metrics::Key, value: &DebugValue) -> bool {
    key.name() == "wireframe_native_handler_duration_seconds"
        && key.labels().next().is_none()
        && matches!(value, DebugValue::Histogram(values) if values.len() == 1)
}
