//! Observability of native sessions that end on a session error.
//!
//! A session error closes the connection. Operators need to see why without
//! parsing error text, so the driver records a bounded `error_class` label in
//! both `wireframe_native_session_terminations_total` and the termination
//! warning. Clean close and cancellation must not move the counter.
use std::sync::{Arc, atomic::AtomicUsize};

use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};
use tracing_test::traced_test;
use wireframe::{adapter::NativeApp, metrics::NATIVE_SESSION_TERMINATIONS};

use super::support::{
    LineFraming,
    Recorder,
    TestAdapter,
    TestHandler,
    TestResult,
    duplex,
    prepare,
    write_line,
    write_raw,
};

/// Result type naming an owned connection pair.
type ConnectionResult = Result<
    (
        tokio::io::DuplexStream,
        tokio::task::JoinHandle<std::io::Result<()>>,
    ),
    Box<dyn std::error::Error + Send + Sync>,
>;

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

/// Whether `record` names `value` for the structured field `key`.
fn names_field(record: &str, key: &str, value: &str) -> bool {
    record.contains(&format!("{key}={value}")) || record.contains(&format!("{key}=\"{value}\""))
}

/// Malformed input and a contract violation are counted under their classes.
#[test]
fn session_errors_are_counted_under_their_bounded_classes() -> TestResult {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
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
    for (class, expected) in [
        ("malformed", 1),
        ("contract", 1),
        ("adapter", 0),
        ("resource_exhausted", 0),
        ("transport", 0),
    ] {
        let actual = counts
            .iter()
            .filter(|(label, _)| label == class)
            .map(|(_, count)| *count)
            .sum::<u64>();
        if actual != expected {
            return Err(
                format!("error_class={class} should count {expected}, got {actual}").into(),
            );
        }
    }
    Ok(())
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
    logs_assert(|lines: &[&str]| {
        let found = lines.iter().any(|line| {
            line.contains(" WARN ")
                && line.contains("native connection terminated with a session error")
                && names_field(line, "error_class", "malformed")
        });
        if found {
            Ok(())
        } else {
            Err(format!("no warning named error_class=malformed: {lines:?}"))
        }
    });
    Ok(())
}
