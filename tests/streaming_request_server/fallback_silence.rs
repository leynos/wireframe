//! The parked path keeps the no-fallback warning, silence, and service.
//!
//! A buffered message parked behind a live body whose identifier has no route
//! is dropped with the existing warning once the slot frees, and the
//! connection then serves the message parked behind it.

use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use futures::StreamExt;
use rstest::rstest;
use tokio::{sync::Notify, time::timeout};
use wireframe::{
    app::{Envelope, Packet},
    correlation::CorrelatableFrame,
};
use wireframe_testing::{LoggerHandle, TestResult, logger};

use super::{
    fallback::{
        CONTROL_KEY,
        CONTROL_ROUTE,
        FIRST_KEY,
        FIRST_UNKNOWN,
        ParkedRequest,
        assert_live_reply,
        finish_body,
        open_body,
        read_envelope,
        send_complete,
        serve_routes,
    },
    support::{Client, close_client, connect},
};

/// Window in which no unexpected frame may arrive.
const SETTLE_WAIT: Duration = Duration::from_millis(200);

/// The parked path keeps the no-fallback warning, silence, and service.
#[rstest]
#[tokio::test]
async fn the_parked_path_keeps_the_no_fallback_warning(mut logger: LoggerHandle) -> TestResult {
    logger.clear();
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let server = serve_routes(
        Arc::clone(&started),
        Arc::clone(&release),
        Arc::clone(&seen),
        false,
    )
    .await?;
    let (live_reply, control_reply, extra) = server
        .run(async move |running| {
            run_parked_silence_script(running.address, &started, &release).await
        })
        .await?;

    assert_live_reply(&live_reply);
    assert_control_reply(&control_reply);
    assert_no_extra_reply(extra);
    assert_warning(&mut logger, FIRST_UNKNOWN, 77)?;
    Ok(())
}

/// Drive the unknown parked request and control reply across one connection.
async fn run_parked_silence_script(
    address: SocketAddr,
    started: &Notify,
    release: &Notify,
) -> TestResult<(Envelope, Envelope, bool)> {
    let mut client = connect(address).await?;
    send_parked_requests(&mut client, started, release).await?;
    collect_parked_replies(&mut client).await
}

/// Hold the live body open while sending both parked requests, then finish it.
async fn send_parked_requests(
    client: &mut Client,
    started: &Notify,
    release: &Notify,
) -> TestResult<()> {
    open_body(client, started).await?;
    send_complete(
        client,
        ParkedRequest {
            route: FIRST_UNKNOWN,
            correlation_id: 77,
            key: FIRST_KEY,
            body: b"ignored",
        },
    )
    .await?;
    send_complete(
        client,
        ParkedRequest {
            route: CONTROL_ROUTE,
            correlation_id: 78,
            key: CONTROL_KEY,
            body: b"control",
        },
    )
    .await?;
    finish_body(client, release).await
}

/// Read the live and control replies and confirm no extra frame arrives.
async fn collect_parked_replies(client: &mut Client) -> TestResult<(Envelope, Envelope, bool)> {
    let live_reply = read_envelope(client).await?;
    let control_reply = read_envelope(client).await?;
    let extra = reply_within_open(client, SETTLE_WAIT).await?;
    close_client(client).await?;
    Ok((live_reply, control_reply, extra))
}

/// Report whether a reply frame arrives within `wait`, failing on EOF.
async fn reply_within_open(client: &mut Client, wait: Duration) -> TestResult<bool> {
    match timeout(wait, client.next()).await {
        Ok(Some(frame)) => {
            frame?;
            Ok(true)
        }
        Ok(None) => Err("the connection closed while waiting for a reply".into()),
        Err(_) => Ok(false),
    }
}

/// Assert no frame followed the expected replies.
fn assert_no_extra_reply(has_reply: bool) {
    assert!(
        !has_reply,
        "a dropped parked identifier must not produce an extra frame"
    );
}

/// Assert the parked control route answered with its own identity.
fn assert_control_reply(reply: &Envelope) {
    assert_eq!(reply.id(), CONTROL_ROUTE, "the control reply identifier");
    assert_eq!(
        reply.correlation_id(),
        Some(78),
        "the control reply correlation"
    );
    super::support::assert_payload(
        reply.payload_bytes(),
        b"control-reply",
        "the control route should answer after the dropped message",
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
