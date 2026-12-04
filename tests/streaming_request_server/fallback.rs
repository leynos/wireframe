//! Fallback answers for buffered messages parked behind a live body.
//!
//! A connection delivers one streaming request body at a time. A buffered
//! message that completes while another body owns the dispatch slot is parked
//! and later dispatched through the same selector as a live message. These
//! tests prove an unknown identifier reaches the fallback in arrival order, and
//! that the no-fallback warning and drop survive the parked path.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use bytes::Bytes;
use futures::StreamExt;
use rstest::rstest;
use tokio::sync::Notify;
use wireframe::{
    app::{Envelope, Packet, ResponseHandler, StreamingHandler, WireframeApp},
    correlation::CorrelatableFrame,
    request::{RequestBodyStream, RequestParts},
    response::Response,
    test_helpers,
};
use wireframe_testing::{LoggerHandle, TestResult, logger};

use super::support::{
    BUFFER_CAPACITY,
    Client,
    LIVE_KEY,
    RunningServer,
    STREAM_ROUTE,
    bounded,
    close_client,
    connect,
    finish_server,
    read_reply,
    reply_within,
    send_envelope,
    send_envelope_with,
    serve_with,
};

/// Identifier of the first unknown buffered message.
const FIRST_UNKNOWN: u32 = 8_001;
/// Identifier of the second unknown buffered message.
const SECOND_UNKNOWN: u32 = 8_002;
/// Identifier of the buffered control route.
const CONTROL_ROUTE: u32 = 92;
/// Assembly key of the first parked buffered message.
const FIRST_KEY: u64 = 31;
/// Assembly key of the second parked buffered message.
const SECOND_KEY: u64 = 32;
/// Assembly key of the parked control-route message.
const CONTROL_KEY: u64 = 33;
/// Window in which no unexpected frame may arrive.
const SETTLE_WAIT: Duration = Duration::from_millis(200);

/// A request observed by the fallback handler.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Seen {
    /// Original message identifier.
    id: u32,
    /// Original correlation identifier.
    correlation_id: Option<u64>,
    /// Original payload bytes after assembly.
    payload: Vec<u8>,
}

/// Handler that holds its body open until released, then replies.
fn holding_handler(started: Arc<Notify>, release: Arc<Notify>) -> StreamingHandler {
    Arc::new(move |_parts: RequestParts, mut body: RequestBodyStream| {
        let start_signal = Arc::clone(&started);
        let release_signal = Arc::clone(&release);
        Box::pin(async move {
            start_signal.notify_one();
            release_signal.notified().await;
            while body.next().await.is_some() {}
            Some(Bytes::from_static(b"live"))
        })
    })
}

/// Handler for the registered buffered control route.
fn control_handler() -> ResponseHandler<Envelope> {
    Arc::new(|request: &Envelope| {
        let reply = Envelope::new(
            request.id(),
            request.correlation_id(),
            b"control-reply".to_vec(),
        );
        Box::pin(async move { Response::Single(reply) })
    })
}

/// Fallback that records its request and answers with `fallback:<id>`.
fn recording_fallback(seen: Arc<Mutex<Vec<Seen>>>) -> ResponseHandler<Envelope> {
    Arc::new(move |request: &Envelope| {
        if let Ok(mut records) = seen.lock() {
            records.push(Seen {
                id: request.id(),
                correlation_id: request.correlation_id(),
                payload: request.payload_bytes().to_vec(),
            });
        }
        let reply = Envelope::new(
            request.id(),
            request.correlation_id(),
            format!("fallback:{}", request.id()).into_bytes(),
        );
        Box::pin(async move { Response::Single(reply) })
    })
}

/// Serve a holding streaming route, a buffered control route, and an optional
/// fallback.
async fn serve_routes(
    started: Arc<Notify>,
    release: Arc<Notify>,
    seen: Arc<Mutex<Vec<Seen>>>,
    with_fallback: bool,
) -> TestResult<RunningServer> {
    serve_with(move || {
        let holding = holding_handler(Arc::clone(&started), Arc::clone(&release));
        let mut app: super::support::TestApp = WireframeApp::new()?
            .buffer_capacity(BUFFER_CAPACITY)
            .with_message_assembler(test_helpers::TestAssembler)
            .route_response(CONTROL_ROUTE, control_handler())?
            .streaming_route(STREAM_ROUTE, holding)?;
        if with_fallback {
            app = app.fallback(recording_fallback(Arc::clone(&seen)));
        }
        Ok(app)
    })
    .await
}

/// Open a live streaming body and wait until its handler owns the slot.
async fn open_body(client: &mut Client, started: &Notify) -> TestResult {
    let first = test_helpers::first_frame_payload(LIVE_KEY.into(), b"start", false, None)?;
    send_envelope(client, STREAM_ROUTE, &first).await?;
    bounded("the live handler starting", started.notified()).await
}

/// Release the live handler and complete its body.
async fn finish_body(client: &mut Client, release: &Notify) -> TestResult {
    release.notify_one();
    let last = test_helpers::continuation_frame_payload(LIVE_KEY.into(), 1.into(), b"end", true)?;
    send_envelope(client, STREAM_ROUTE, &last).await
}

/// One complete buffered message to send while a live body owns the slot.
struct ParkedRequest<'a> {
    /// Route identifier the message addresses.
    route: u32,
    /// Correlation identifier carried by the message.
    correlation_id: u64,
    /// Assembly key of the message.
    key: u64,
    /// Assembled body bytes.
    body: &'a [u8],
}

/// Send one complete buffered assembly frame.
async fn send_complete(client: &mut Client, request: ParkedRequest<'_>) -> TestResult {
    let payload = test_helpers::first_frame_payload(request.key.into(), request.body, true, None)?;
    send_envelope_with(client, request.route, request.correlation_id, &payload).await
}

/// Assert the fallback observed exactly `expected`.
fn assert_seen(seen: &[Seen], expected: &[Seen], expectation: &str) {
    assert_eq!(seen, expected, "{expectation}");
}

/// Assert no frame followed the expected replies.
fn assert_no_extra_reply(has_reply: bool) {
    assert!(
        !has_reply,
        "a dropped parked identifier must not produce an extra frame"
    );
}

/// Return whether `record` is the no-handler warning for an identifier.
fn is_unknown_warning(record: &logtest::Record, message_id: u32, correlation_id: u64) -> bool {
    record.level() == log::Level::Warn
        && record.args().contains("no handler for message id")
        && record.args().contains(&format!("message_id={message_id}"))
        && record
            .args()
            .contains(&format!("correlation_id=Some({correlation_id})"))
}

/// Assert a warning naming the dropped identifier and its correlation.
fn assert_warning(log: &mut LoggerHandle, message_id: u32, correlation_id: u64) -> TestResult {
    while let Some(record) = log.pop() {
        if is_unknown_warning(&record, message_id, correlation_id) {
            return Ok(());
        }
    }
    Err("the parked unknown identifier should be logged with its identity".into())
}

/// Parked unknown identifiers reach the fallback in arrival order.
#[tokio::test]
async fn parked_unknown_identifiers_reach_the_fallback_in_order() -> TestResult {
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let server = serve_routes(
        Arc::clone(&started),
        Arc::clone(&release),
        Arc::clone(&seen),
        true,
    )
    .await?;
    let mut client = connect(server.address).await?;

    park_two_unknown_messages(&mut client, &started, &release).await?;
    let live_reply = read_reply(&mut client).await?;
    let first_reply = read_reply(&mut client).await?;
    let second_reply = read_reply(&mut client).await?;
    close_client(&mut client).await?;
    finish_server(server).await?;

    assert_parked_order(&seen, &live_reply, &first_reply, &second_reply)
}

/// Open a live body, then park two unknown buffered messages behind it.
async fn park_two_unknown_messages(
    client: &mut Client,
    started: &Notify,
    release: &Notify,
) -> TestResult {
    open_body(client, started).await?;
    send_complete(
        client,
        ParkedRequest {
            route: FIRST_UNKNOWN,
            correlation_id: 11,
            key: FIRST_KEY,
            body: b"first",
        },
    )
    .await?;
    send_complete(
        client,
        ParkedRequest {
            route: SECOND_UNKNOWN,
            correlation_id: 12,
            key: SECOND_KEY,
            body: b"second",
        },
    )
    .await?;
    finish_body(client, release).await
}

/// Assert the live reply came first and the fallback saw both parked requests.
fn assert_parked_order(
    seen: &Arc<Mutex<Vec<Seen>>>,
    live_reply: &[u8],
    first_reply: &[u8],
    second_reply: &[u8],
) -> TestResult {
    super::support::assert_payload(
        live_reply,
        b"live",
        "the live body should be answered first",
    );
    super::support::assert_payload(
        first_reply,
        b"fallback:8001",
        "the first parked message should reach the fallback",
    );
    super::support::assert_payload(
        second_reply,
        b"fallback:8002",
        "parked replies must keep arrival order",
    );
    let observed = seen
        .lock()
        .map(|guard| guard.to_vec())
        .map_err(|_| "the fallback recorder was poisoned")?;
    assert_seen(
        &observed,
        &[
            Seen {
                id: FIRST_UNKNOWN,
                correlation_id: Some(11),
                payload: b"first".to_vec(),
            },
            Seen {
                id: SECOND_UNKNOWN,
                correlation_id: Some(12),
                payload: b"second".to_vec(),
            },
        ],
        "the fallback must see parked requests in arrival order with their identities",
    );
    Ok(())
}

/// The parked path keeps the no-fallback warning, silence, and service.
#[rstest]
#[tokio::test]
async fn the_parked_path_keeps_the_no_fallback_warning(mut logger: LoggerHandle) -> TestResult {
    logger.clear();
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let server = serve_routes(
        Arc::clone(&started),
        Arc::clone(&release),
        Arc::clone(&seen),
        false,
    )
    .await?;
    let mut client = connect(server.address).await?;

    open_body(&mut client, &started).await?;
    send_complete(
        &mut client,
        ParkedRequest {
            route: FIRST_UNKNOWN,
            correlation_id: 77,
            key: FIRST_KEY,
            body: b"ignored",
        },
    )
    .await?;
    send_complete(
        &mut client,
        ParkedRequest {
            route: CONTROL_ROUTE,
            correlation_id: 78,
            key: CONTROL_KEY,
            body: b"control",
        },
    )
    .await?;
    finish_body(&mut client, &release).await?;
    let live_reply = read_reply(&mut client).await?;
    let control_reply = read_reply(&mut client).await?;
    let extra = reply_within(&mut client, SETTLE_WAIT).await?;
    close_client(&mut client).await?;
    finish_server(server).await?;

    super::support::assert_payload(
        &live_reply,
        b"live",
        "the live body should be answered first",
    );
    super::support::assert_payload(
        &control_reply,
        b"control-reply",
        "the control route should answer after the dropped message",
    );
    assert_no_extra_reply(extra);
    assert_warning(&mut logger, FIRST_UNKNOWN, 77)?;
    Ok(())
}
