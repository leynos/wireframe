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
    let recorder = Recorder::default();
    let drops = Arc::new(AtomicUsize::new(0));
    let adapter = TestAdapter::new(recorder.clone(), Arc::clone(&drops));
    let handler = TestHandler::new(recorder.clone());
    let teardown_recorder = recorder.clone();
    let app = NativeApp::new(adapter, LineFraming::default(), handler)
        .on_connection_setup(|| async { TestLent { label: "lent" } })?
        .on_connection_teardown(move |lent: TestLent| {
            let teardown_log = teardown_recorder.clone();
            async move {
                teardown_log.push(format!("teardown:{}", lent.label));
            }
        })?;
    let prepared = prepare(app).await?;
    let (mut client, server) = duplex();
    let task = tokio::spawn({
        let connection = Arc::clone(&prepared);
        async move { connection.handle_connection_result(server).await }
    });
    write_line(&mut client, b"DPANIC").await?;
    let Ok(joined) = tokio::time::timeout(std::time::Duration::from_secs(30), task).await else {
        return Err("handler panic did not finish the connection".into());
    };
    if joined.is_ok() {
        return Err("a handler panic must be re-raised".into());
    }
    let events = recorder.snapshot();
    if !events
        .iter()
        .any(|event| event.starts_with("abandon:") && event.contains("processing_panicked"))
    {
        return Err(format!("pending context was not abandoned as panicked: {events:?}").into());
    }
    if !events.iter().any(|event| event == "teardown:lent") {
        return Err(format!("teardown did not observe the lent state: {events:?}").into());
    }
    if drops.load(Ordering::Relaxed) != 1 {
        return Err("the abandoned reply context must drop exactly once".into());
    }
    Ok(())
}

#[tokio::test]
async fn adapter_classify_panic_drops_contexts_without_abandon() -> TestResult {
    let recorder = Recorder::default();
    let drops = Arc::new(AtomicUsize::new(0));
    let adapter = TestAdapter::new(recorder.clone(), Arc::clone(&drops));
    let handler = TestHandler::new(recorder.clone());
    let prepared = prepare(NativeApp::new(adapter, LineFraming::default(), handler)).await?;
    let (mut client, server) = duplex();
    let task = tokio::spawn({
        let connection = Arc::clone(&prepared);
        async move { connection.handle_connection_result(server).await }
    });
    write_line(&mut client, b"Tpayload").await?;
    let Ok(joined) = tokio::time::timeout(std::time::Duration::from_secs(30), task).await else {
        return Err("classify panic did not finish the connection".into());
    };
    if joined.is_ok() {
        return Err("a classify panic must be re-raised".into());
    }
    let events = recorder.snapshot();
    if events.iter().any(|event| event.starts_with("abandon:")) {
        return Err(format!("a torn adapter must not receive abandon calls: {events:?}").into());
    }
    if drops.load(Ordering::Relaxed) != 1 {
        return Err("the pending reply context must be dropped once".into());
    }
    Ok(())
}

#[tokio::test]
async fn adapter_complete_panic_re_raises() -> TestResult {
    let recorder = Recorder::default();
    let drops = Arc::new(AtomicUsize::new(0));
    let adapter = TestAdapter::new(recorder.clone(), Arc::clone(&drops));
    let handler = TestHandler::new(recorder.clone());
    let prepared = prepare(NativeApp::new(adapter, LineFraming::default(), handler)).await?;
    let (mut client, server) = duplex();
    let task = tokio::spawn({
        let connection = Arc::clone(&prepared);
        async move { connection.handle_connection_result(server).await }
    });
    write_line(&mut client, b"DCPANIC").await?;
    let Ok(joined) = tokio::time::timeout(std::time::Duration::from_secs(30), task).await else {
        return Err("complete panic did not finish the connection".into());
    };
    if joined.is_ok() {
        return Err("a complete panic must be re-raised".into());
    }
    if !recorder.has("complete:") {
        return Err("complete must have been called before the panic".into());
    }
    if drops.load(Ordering::Relaxed) != 1 {
        return Err("the completed context must drop exactly once".into());
    }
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

/// Panicking while abandoning one context must not skip teardown, replace the
/// handler's panic, or hide the torn-state error event.
#[traced_test]
#[tokio::test]
async fn abandon_panic_preserves_teardown_and_original_panic() -> TestResult {
    let recorder = Recorder::default();
    let drops = Arc::new(AtomicUsize::new(0));
    let adapter = TestAdapter::new(recorder.clone(), Arc::clone(&drops));
    let handler = TestHandler::new(recorder.clone());
    let teardown_recorder = recorder.clone();
    let app = NativeApp::new(adapter, LineFraming::default(), handler)
        .on_connection_setup(|| async { TestLent { label: "lent" } })?
        .on_connection_teardown(move |lent: TestLent| {
            let teardown_log = teardown_recorder.clone();
            async move {
                teardown_log.push(format!("teardown:{}", lent.label));
            }
        })?;
    let prepared = prepare(app).await?;
    let (mut client, server) = duplex();
    let task = tokio::spawn({
        let connection = Arc::clone(&prepared);
        async move { connection.handle_connection_result(server).await }
    });
    write_line(&mut client, b"W").await?;
    let Ok(joined) = tokio::time::timeout(std::time::Duration::from_secs(30), task).await else {
        return Err("abandon panic did not finish the connection".into());
    };
    let Err(join_error) = joined else {
        return Err("the handler panic must be re-raised".into());
    };
    if !join_error.is_panic() {
        return Err(format!("join error was not the handler panic: {join_error}").into());
    }
    let events = recorder.snapshot();
    if !events.iter().any(|event| event == "teardown:lent") {
        return Err(format!("abandon panic skipped teardown: {events:?}").into());
    }
    if drops.load(Ordering::Relaxed) != 2 {
        return Err(format!(
            "both pending contexts must drop exactly once, got {}",
            drops.load(Ordering::Relaxed)
        )
        .into());
    }
    logs_assert(|lines: &[&str]| {
        let found = lines
            .iter()
            .any(|line| line.contains(" ERROR ") && line.contains("native adapter state is torn"));
        if found {
            Ok(())
        } else {
            Err(format!("no torn-state error event: {lines:?}"))
        }
    });
    Ok(())
}
