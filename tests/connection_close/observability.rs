//! Observability of a close a handler asked for.
//!
//! Metrics are captured on the current thread, so the scenario runs on a
//! current-thread runtime under a local recorder.

use metrics_util::debugging::{DebugValue, DebuggingRecorder};
use tokio::net::TcpStream;
use wireframe::{
    close::CloseMode,
    metrics::{CODEC_ERRORS, CONNECTION_PANICS, ERRORS_TOTAL},
};
use wireframe_testing::{LoggerHandle, TestResult};

use super::{
    FAREWELL,
    FAREWELL_ROUTE,
    farewell_handler,
    support::{
        CloseFixture,
        DRAIN_DEADLINE,
        expect_end_of_stream,
        read_reply,
        send_request,
        spawn_server,
        stop,
    },
};

/// Counters that must stay at zero when a connection is closed on purpose.
const ERROR_COUNTERS: [&str; 3] = [ERRORS_TOTAL, CONNECTION_PANICS, CODEC_ERRORS];

/// Run one reply-then-close exchange and stop the server.
async fn reply_then_close() -> TestResult {
    let (fixture, app) = CloseFixture::new()?;
    let handler = farewell_handler(CloseMode::graceful(DRAIN_DEADLINE));
    let (addr, shutdown) = spawn_server(app.route_response(FAREWELL_ROUTE, handler)?).await?;
    let mut client = TcpStream::connect(addr).await?;
    send_request(&mut client, FAREWELL_ROUTE, b"").await?;
    if read_reply(&mut client).await? != FAREWELL {
        return Err("the peer should read the handler's reply before the close".into());
    }
    expect_end_of_stream(&mut client).await?;
    fixture.expect_teardowns(1).await?;
    stop(&shutdown).await
}

/// A handler closing its own connection is a normal completion.
///
/// No error counter moves, and nothing is logged at warning level or
/// above.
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

    for (key, _, _, value) in snapshotter.snapshot().into_vec() {
        let name = key.key().name();
        let counted = matches!(value, DebugValue::Counter(count) if count > 0);
        if counted && ERROR_COUNTERS.contains(&name) {
            return Err(format!("a requested close was counted as an error by {name}").into());
        }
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
