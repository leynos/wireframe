//! Settlement and fault behaviour: every accepted context is completed or
//! abandoned exactly once, and a panic in an adapter call tears the state.

mod property;
mod runner;
mod script;

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use tracing_test::traced_test;
use wireframe::adapter::{NativeApp, NativeLimits};

use super::support::{
    LineFraming,
    Recorder,
    TestAdapter,
    TestHandler,
    TestLent,
    TestResult,
    duplex,
    prepare,
    write_line,
};

#[tokio::test]
async fn handler_panic_abandons_pending_with_processing_panicked() -> TestResult {
    let AbandonFixture {
        recorder,
        drops,
        mut client,
        task,
    } = spawn_abandon_connection().await?;
    write_line(&mut client, b"DPANIC").await?;
    let message = join_panic(task).await?;
    assert_panic_payload(&message, "handler panic requested")?;
    let events = recorder.snapshot();
    if !events
        .iter()
        .any(|event| event.starts_with("abandon:") && event.contains("processing_panicked"))
    {
        return Err(format!("pending context was not abandoned as panicked: {events:?}").into());
    }
    assert_teardown_and_drops(&recorder, &drops, 1)?;
    Ok(())
}

#[tokio::test]
async fn adapter_classify_panic_drops_contexts_without_abandon() -> TestResult {
    let AbandonFixture {
        recorder,
        drops,
        mut client,
        task,
    } = spawn_abandon_connection().await?;
    write_line(&mut client, b"Tpayload").await?;
    let _message = join_panic(task).await?;
    let events = recorder.snapshot();
    if events.iter().any(|event| event.starts_with("abandon:")) {
        return Err(format!("a torn adapter must not receive abandon calls: {events:?}").into());
    }
    assert_teardown_and_drops(&recorder, &drops, 1)?;
    Ok(())
}

#[tokio::test]
async fn adapter_complete_panic_re_raises() -> TestResult {
    let AbandonFixture {
        recorder,
        drops,
        mut client,
        task,
    } = spawn_abandon_connection().await?;
    write_line(&mut client, b"DCPANIC").await?;
    let _message = join_panic(task).await?;
    if !recorder.has("complete:") {
        return Err("complete must have been called before the panic".into());
    }
    assert_teardown_and_drops(&recorder, &drops, 1)?;
    Ok(())
}

#[tokio::test]
async fn early_close_abandons_remaining_accepted_contexts_as_closed() -> TestResult {
    let recorder = Recorder::default();
    let drops = Arc::new(AtomicUsize::new(0));
    let adapter = TestAdapter::new(recorder.clone(), Arc::clone(&drops));
    let handler = TestHandler::new(recorder.clone());
    let limits = NativeLimits::new(
        std::num::NonZeroUsize::new(4).unwrap_or(std::num::NonZeroUsize::MIN),
        std::num::NonZeroUsize::new(4).unwrap_or(std::num::NonZeroUsize::MIN),
    )?;
    let app = NativeApp::new(adapter, LineFraming::default(), handler).with_limits(limits);
    let prepared = prepare(app).await?;
    let (mut client, server) = duplex();
    let task = tokio::spawn({
        let connection = Arc::clone(&prepared);
        async move { connection.handle_connection_result(server).await }
    });
    write_line(&mut client, b"B3CLOSE").await?;
    let Ok(result) = tokio::time::timeout(std::time::Duration::from_secs(30), task).await else {
        return Err("early close did not finish the connection".into());
    };
    result??;
    let events = recorder.snapshot();
    let abandoned: Vec<_> = events
        .iter()
        .filter(|event| event.starts_with("abandon:"))
        .collect();
    if abandoned.len() != 2 {
        return Err(format!("expected two abandoned contexts, got {abandoned:?}").into());
    }
    if !abandoned.iter().all(|event| event.ends_with(":closed")) {
        return Err(
            format!("remaining contexts must be abandoned as closed: {abandoned:?}").into(),
        );
    }
    if drops.load(Ordering::Relaxed) != 3 {
        return Err("each of the three contexts must drop exactly once".into());
    }
    Ok(())
}

/// Extract the string payload of a task panic for message assertions.
fn panic_message(join_error: tokio::task::JoinError) -> Result<String, String> {
    let payload = join_error.into_panic();
    if let Some(message) = payload.downcast_ref::<&str>() {
        return Ok((*message).to_owned());
    }
    if let Some(message) = payload.downcast_ref::<String>() {
        return Ok(message.clone());
    }
    Err("panic payload was not a string".to_owned())
}

/// Connection, recorder and task shared by the abandonment-panic tests.
struct AbandonFixture {
    /// Recorded adapter, handler and teardown events.
    recorder: Recorder,
    /// Shared reply-context drop counter.
    drops: Arc<AtomicUsize>,
    /// Client end of the duplex transport.
    client: tokio::io::DuplexStream,
    /// Spawned connection task.
    task: tokio::task::JoinHandle<std::io::Result<()>>,
}

/// Prepare an application with a recording teardown hook and spawn one
/// connection against a duplex transport.
async fn spawn_abandon_connection()
-> Result<AbandonFixture, Box<dyn std::error::Error + Send + Sync>> {
    let recorder = Recorder::default();
    let drops = Arc::new(AtomicUsize::new(0));
    let adapter = TestAdapter::new(recorder.clone(), Arc::clone(&drops));
    let handler = TestHandler::new(recorder.clone());
    let teardown_log = recorder.clone();
    let app = NativeApp::new(adapter, LineFraming::default(), handler)
        .on_connection_setup(|| async { TestLent { label: "lent" } })?
        .on_connection_teardown(move |lent: TestLent| {
            let log = teardown_log.clone();
            async move {
                log.push(format!("teardown:{}", lent.label));
            }
        })?;
    let prepared = prepare(app).await?;
    let (client, server) = duplex();
    let task = tokio::spawn({
        let connection = Arc::clone(&prepared);
        async move { connection.handle_connection_result(server).await }
    });
    Ok(AbandonFixture {
        recorder,
        drops,
        client,
        task,
    })
}

/// Await a connection task and return the message of its re-raised panic.
async fn join_panic(
    task: tokio::task::JoinHandle<std::io::Result<()>>,
) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    let Ok(joined) = tokio::time::timeout(std::time::Duration::from_secs(30), task).await else {
        return Err("the connection task did not finish".into());
    };
    let Err(join_error) = joined else {
        return Err("the connection task must re-raise its panic".into());
    };
    if !join_error.is_panic() {
        return Err(format!("join error was not a panic: {join_error}").into());
    }
    Ok(panic_message(join_error)?)
}

/// Assert teardown observed the lent state and `expected` contexts dropped
/// exactly once.
fn assert_teardown_and_drops(
    recorder: &Recorder,
    drops: &AtomicUsize,
    expected: usize,
) -> TestResult {
    let events = recorder.snapshot();
    if !events.iter().any(|event| event == "teardown:lent") {
        return Err(format!("abandon panic skipped teardown: {events:?}").into());
    }
    let dropped = drops.load(Ordering::Relaxed);
    if dropped != expected {
        return Err(
            format!("expected {expected} contexts to drop exactly once, got {dropped}").into(),
        );
    }
    Ok(())
}

/// Predicate passed to `logs_assert` for the torn-state error event.
fn torn_state_logged(lines: &[&str]) -> Result<(), String> {
    let found = lines
        .iter()
        .any(|line| line.contains(" ERROR ") && line.contains("native adapter state is torn"));
    if found {
        Ok(())
    } else {
        Err(format!("no torn-state error event: {lines:?}"))
    }
}

/// Assert a re-raised panic payload names `needle`.
fn assert_panic_payload(message: &str, needle: &str) -> TestResult {
    if message.contains(needle) {
        return Ok(());
    }
    Err(format!("re-raised payload did not contain {needle:?}: {message}").into())
}

/// One scripted frame whose connection must panic with `payload`, run teardown
/// and drop both accepted contexts.
struct AbandonCase {
    /// Inbound line that triggers the panic path.
    frame: &'static [u8],
    /// Message the re-raised panic payload must contain.
    payload: &'static str,
}

/// Drive one `AbandonCase` and check teardown and drops.
async fn assert_abandon_case(case: AbandonCase) -> TestResult {
    let AbandonFixture {
        recorder,
        drops,
        mut client,
        task,
    } = spawn_abandon_connection().await?;
    write_line(&mut client, case.frame).await?;
    let message = join_panic(task).await?;
    assert_panic_payload(&message, case.payload)?;
    assert_teardown_and_drops(&recorder, &drops, 2)
}

/// Panicking while abandoning a context with clean processing must still run
/// teardown and re-raise the cleanup panic afterwards.
#[traced_test]
#[tokio::test]
async fn abandon_panic_without_processing_panic_is_re_raised() -> TestResult {
    assert_abandon_case(AbandonCase {
        frame: b"V",
        payload: "abandon panic requested",
    })
    .await?;
    logs_assert(torn_state_logged);
    Ok(())
}

/// Panicking while abandoning one context must not skip teardown, replace the
/// handler's panic, or hide the torn-state error event.
#[traced_test]
#[tokio::test]
async fn abandon_panic_preserves_teardown_and_original_panic() -> TestResult {
    assert_abandon_case(AbandonCase {
        frame: b"W",
        payload: "handler panic requested",
    })
    .await?;
    logs_assert(torn_state_logged);
    Ok(())
}
