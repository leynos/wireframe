//! Observability of a close a handler asked for.
//!
//! A handler that closes its own connection completes normally: no error
//! counter moves, and nothing is logged at warning level or above.
//!
//! The scenario has a test binary to itself. Log capture is process-wide, so a
//! sibling test logging a warning at the same moment would be reported as this
//! close's log; with one test in the process there is nothing to interleave.
//! Metrics are captured on the current thread, so the scenario runs on a
//! current-thread runtime under a local recorder.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

#[path = "common/server_harness.rs"]
mod server_harness;

use std::{sync::Arc, time::Duration};

use bytes::{BufMut, BytesMut};
use metrics_util::{
    CompositeKey,
    debugging::{DebugValue, DebuggingRecorder, Snapshotter},
};
use server_harness::{EVENT_TIMEOUT, read_frame, spawn_server, stop};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};
use wireframe::{
    app::{Envelope, Packet, ResponseHandler, WireframeApp},
    close::CloseMode,
    correlation::CorrelatableFrame,
    metrics::{CODEC_ERRORS, CONNECTION_PANICS, ERRORS_TOTAL, FRAMES_PROCESSED},
    response::Response,
    serializer::{BincodeSerializer, Serializer},
};
use wireframe_testing::{LoggerHandle, TestResult};

/// Route whose handler replies and then closes its own connection.
const FAREWELL_ROUTE: u32 = 7;
/// Reply payload written before the close.
const FAREWELL: &[u8] = b"farewell";
/// Counters that must stay at zero when a connection is closed on purpose.
const ERROR_COUNTERS: [&str; 3] = [ERRORS_TOTAL, CONNECTION_PANICS, CODEC_ERRORS];

/// Build the handler that replies with [`FAREWELL`] and closes gracefully.
fn farewell_handler() -> ResponseHandler<Envelope> {
    Arc::new(|request: &Envelope, _| {
        let correlation = request.correlation_id();
        Box::pin(async move {
            Response::Single(Envelope::new(
                FAREWELL_ROUTE,
                correlation,
                FAREWELL.to_vec(),
            ))
            .close_after(CloseMode::graceful(Duration::from_secs(30)))
        })
    })
}

/// Run one reply-then-close exchange and stop the server.
async fn reply_then_close() -> TestResult {
    let default_app: WireframeApp = WireframeApp::default();
    let app = default_app.route_response(FAREWELL_ROUTE, farewell_handler())?;
    let (addr, shutdown) = spawn_server(app).await?;
    let mut client = TcpStream::connect(addr).await?;

    let request = BincodeSerializer
        .serialize(&Envelope::new(FAREWELL_ROUTE, Some(1), Vec::new()))
        .map_err(|error| format!("serialize request: {error}"))?;
    let mut framed = BytesMut::with_capacity(4 + request.len());
    framed.put_u32(u32::try_from(request.len())?);
    framed.extend_from_slice(&request);
    client.write_all(&framed).await?;

    let frame = timeout(EVENT_TIMEOUT, read_frame(&mut client))
        .await
        .map_err(|_| "no reply frame arrived in time")??;
    let (reply, consumed) = BincodeSerializer
        .deserialize::<Envelope>(&frame)
        .map_err(|error| format!("decode reply: {error}"))?;
    if consumed != frame.len() {
        return Err("the reply frame should hold exactly one envelope".into());
    }
    if reply.into_parts().into_payload() != FAREWELL {
        return Err("the peer should read the handler's reply before the close".into());
    }
    let mut rest = [0u8; 16];
    let read = timeout(EVENT_TIMEOUT, client.read(&mut rest))
        .await
        .map_err(|_| "the server left the connection open")??;
    if read != 0 {
        return Err("the stream should end after the reply".into());
    }
    stop(&shutdown).await
}

/// One captured metric: its composite key and recorded value.
type CounterRow = (CompositeKey, DebugValue);

#[test]
fn a_handler_requested_close_is_neither_logged_nor_counted_as_an_error() -> TestResult {
    let mut logs = LoggerHandle::new();
    logs.clear();
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;

    metrics::with_local_recorder(&recorder, || runtime.block_on(reply_then_close()))?;

    check_counters(&snapshotter)?;
    // Emitted through the same subscriber the scenario uses, so an empty
    // warning scan is meaningful only after this record is captured.
    tracing::debug!(
        target: "connection_close_observability",
        "logger positive control"
    );
    check_logs(&mut logs)
}

/// Keep the snapshot rows and the values recorded for them.
fn snapshot_rows(snapshotter: &Snapshotter) -> Vec<CounterRow> {
    snapshotter
        .snapshot()
        .into_vec()
        .into_iter()
        .map(|(key, _, _, value)| (key, value))
        .collect()
}

/// Whether a recorded value is a counter that has moved at least once.
fn is_counted(value: &DebugValue) -> bool {
    matches!(value, DebugValue::Counter(count) if *count > 0)
}

/// The first error counter that recorded a value, if any.
fn first_error_counter(rows: &[CounterRow]) -> Option<&str> {
    rows.iter()
        .find(|(key, value)| is_counted(value) && ERROR_COUNTERS.contains(&key.key().name()))
        .map(|(key, _)| key.key().name())
}

/// The positive control: a recorder that captured nothing would make the
/// zero error counts meaningless.
fn saw_processed_frames(rows: &[CounterRow]) -> bool {
    rows.iter()
        .any(|(key, value)| is_counted(value) && key.key().name() == FRAMES_PROCESSED)
}

/// Assert the exchange moved no error counter and did count processed frames.
fn check_counters(snapshotter: &Snapshotter) -> TestResult {
    let rows = snapshot_rows(snapshotter);
    if let Some(name) = first_error_counter(&rows) {
        return Err(format!("a requested close was counted as an error by {name}").into());
    }
    if !saw_processed_frames(&rows) {
        return Err("the recorder did not observe the exchange's frame counter".into());
    }
    Ok(())
}

/// Assert a requested close logged nothing at warning level or above.
///
/// The positive control proves the capture was installed: without it, an
/// empty buffer would make the warning assertion vacuous.
fn check_logs(logs: &mut LoggerHandle) -> TestResult {
    let mut saw_control = false;
    while let Some(record) = logs.pop() {
        if record.args().contains("logger positive control") {
            saw_control = true;
            continue;
        }
        if record.level() <= log::Level::Warn {
            return Err(format!(
                "a requested close logged [{}] {}",
                record.level(),
                record.args()
            )
            .into());
        }
    }
    if !saw_control {
        return Err("the log capture was not installed for this scenario".into());
    }
    Ok(())
}
