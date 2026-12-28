//! Execution of one generated fault script against the real native driver.
//!
//! Match the connection result against the injected fault and collect witness
//! events so the property test can check settlement after cancellation or panic.

use std::{io, sync::Arc, time::Duration};

use tokio::{
    io::{AsyncWriteExt, duplex},
    sync::Notify,
    time::timeout,
};
use wireframe::adapter::NativeApp;

use super::{
    property::{FaultKind, FaultScript, build_payload, count_multi_dispatch},
    script::{LimitedWrite, ScriptAdapter, ScriptFraming, ScriptHandler, WitnessLog},
};
use crate::support::prepare;

const IO_TIMEOUT: Duration = Duration::from_secs(10);
const DUPLEX_BYTES: usize = 64 * 1024;

/// What one script run observed after its assertions passed.
pub(super) struct ScriptReport {
    /// Fault kind this script exercised.
    pub(super) kind: FaultKind,
    /// Frames in the script that dispatched more than one operation.
    pub(super) multi_dispatch_frames: usize,
    /// Operations that settled exactly once with the expected witness state.
    pub(super) witnesses: usize,
}

async fn spawn_connection(
    script: &FaultScript,
    prepared: Arc<
        wireframe::adapter::PreparedNativeApp<ScriptAdapter, ScriptFraming, ScriptHandler>,
    >,
    server: tokio::io::DuplexStream,
    entered: Arc<Notify>,
) -> Result<tokio::task::JoinHandle<io::Result<()>>, String> {
    if script.kind == FaultKind::Shutdown {
        let shutdown = tokio_util::sync::CancellationToken::new();
        let token = shutdown.clone();
        let handle = tokio::spawn(async move {
            prepared
                .handle_connection_with_shutdown(server, token)
                .await
        });
        timeout(IO_TIMEOUT, entered.notified())
            .await
            .map_err(|_| "blocking handler never entered".to_owned())?;
        shutdown.cancel();
        Ok(handle)
    } else if script.kind == FaultKind::WriteFailure {
        let limited = LimitedWrite::new(server, script.write_limit);
        Ok(tokio::spawn(async move {
            prepared.handle_connection_result(limited).await
        }))
    } else {
        Ok(tokio::spawn(async move {
            prepared.handle_connection_result(server).await
        }))
    }
}

/// What a script's fault kind should make the connection task return.
enum ExpectedOutcome {
    /// The handler panic must propagate through the task join.
    Panic,
    /// Cancellation must finish the task successfully.
    Cancelled,
    /// The task must return an error containing the optional needle.
    Failure(Option<&'static str>),
}

fn expected_outcome(kind: FaultKind) -> ExpectedOutcome {
    match kind {
        FaultKind::HandlerPanic => ExpectedOutcome::Panic,
        FaultKind::Shutdown => ExpectedOutcome::Cancelled,
        FaultKind::ClassifyError => {
            ExpectedOutcome::Failure(Some("adapter failure: scripted classify failure"))
        }
        FaultKind::CompleteError => {
            ExpectedOutcome::Failure(Some("adapter failure: scripted complete failure"))
        }
        FaultKind::EncoderError => {
            ExpectedOutcome::Failure(Some("adapter failure: scripted encode failure"))
        }
        FaultKind::WriteFailure => {
            ExpectedOutcome::Failure(Some("transport failure: scripted write failure"))
        }
        FaultKind::EndOfStream => ExpectedOutcome::Failure(None),
    }
}

fn check_result(
    script: &FaultScript,
    joined: Result<io::Result<()>, tokio::task::JoinError>,
    witnesses: &WitnessLog,
) -> Result<(), String> {
    match expected_outcome(script.kind) {
        ExpectedOutcome::Panic => check_panic(joined, witnesses),
        ExpectedOutcome::Cancelled => check_cancelled(joined, witnesses),
        ExpectedOutcome::Failure(needle) => check_failure(joined, needle),
    }
}

fn check_panic(
    joined: Result<io::Result<()>, tokio::task::JoinError>,
    witnesses: &WitnessLog,
) -> Result<(), String> {
    let join_error = joined.err().ok_or("handler panic did not panic")?;
    if !join_error.is_panic() {
        return Err(format!(
            "handler panic join error was not a panic: {join_error}"
        ));
    }
    require_abandon(
        witnesses.panicked_abandons(),
        "handler panic abandoned no witness",
    )
}

fn check_cancelled(
    joined: Result<io::Result<()>, tokio::task::JoinError>,
    witnesses: &WitnessLog,
) -> Result<(), String> {
    joined
        .map_err(|error| format!("shutdown task join failed: {error}"))?
        .map_err(|error| format!("shutdown returned error: {error}"))?;
    require_abandon(
        witnesses.cancelled_abandons(),
        "shutdown abandoned no witness as cancelled",
    )
}

fn check_failure(
    joined: Result<io::Result<()>, tokio::task::JoinError>,
    needle: Option<&str>,
) -> Result<(), String> {
    let result = joined.map_err(|error| format!("connection task panicked: {error}"))?;
    match needle {
        Some(expected_needle) => require_error(result, expected_needle),
        None => result.map_err(|error| format!("end of stream returned error: {error}")),
    }
}

fn require_abandon(count: u32, message: &str) -> Result<(), String> {
    if count == 0 {
        return Err(message.to_owned());
    }
    Ok(())
}

fn require_error(result: io::Result<()>, needle: &str) -> Result<(), String> {
    match result {
        Ok(()) => Err(format!("expected error containing {needle:?}, got Ok")),
        Err(error) if error.to_string().contains(needle) => Ok(()),
        Err(error) => Err(format!("expected error containing {needle:?}, got {error}")),
    }
}

pub(super) async fn run_script(script: FaultScript) -> Result<ScriptReport, String> {
    let witnesses = WitnessLog::default();
    let entered = Arc::new(Notify::new());
    let adapter = ScriptAdapter::new(witnesses.clone());
    let handler = ScriptHandler::new(Arc::clone(&entered));
    let app = NativeApp::new(adapter, ScriptFraming, handler);
    let prepared = prepare(app)
        .await
        .map_err(|error| format!("prepare failed: {error}"))?;
    let (mut client, server) = duplex(DUPLEX_BYTES);
    client
        .write_all(build_payload(&script).as_bytes())
        .await
        .map_err(|error| format!("client write failed: {error}"))?;
    let handle = spawn_connection(&script, Arc::clone(&prepared), server, entered).await?;
    if script.kind == FaultKind::EndOfStream {
        client
            .shutdown()
            .await
            .map_err(|error| format!("client shutdown failed: {error}"))?;
    }
    let joined = timeout(IO_TIMEOUT, handle)
        .await
        .map_err(|_| "connection task timed out".to_owned())?;
    check_result(&script, joined, &witnesses)?;
    let observed = witnesses.verify()?;
    if observed == 0 {
        return Err("script produced no accepted witness".to_owned());
    }
    Ok(ScriptReport {
        kind: script.kind,
        multi_dispatch_frames: count_multi_dispatch(&script),
        witnesses: observed,
    })
}
