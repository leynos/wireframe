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
use metrics_util::debugging::{DebugValue, DebuggingRecorder};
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
    Arc::new(|request: &Envelope| {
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

    let mut saw_frames = false;
    for (key, _, _, value) in snapshotter.snapshot().into_vec() {
        let name = key.key().name();
        let counted = matches!(value, DebugValue::Counter(count) if count > 0);
        if counted && ERROR_COUNTERS.contains(&name) {
            return Err(format!("a requested close was counted as an error by {name}").into());
        }
        saw_frames |= counted && name == FRAMES_PROCESSED;
    }
    // The positive control: a recorder that captured nothing would make the
    // zero error counts above meaningless.
    if !saw_frames {
        return Err("the recorder did not observe the exchange's frame counter".into());
    }
    while let Some(record) = logs.pop() {
        if record.level() <= log::Level::Warn {
            return Err(format!(
                "a requested close logged [{}] {}",
                record.level(),
                record.args()
            )
            .into());
        }
    }
    Ok(())
}
