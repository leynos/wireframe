//! Multiplex spans record their key and result.
//!
//! A layer captures span fields into a shared log, so the test can check the
//! call span and the session span without depending on subscriber output.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

use std::{
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use bytes::Bytes;
use tokio::{io::AsyncReadExt, time::timeout};
use tracing::{
    Event,
    Subscriber,
    field::{Field, Visit},
    span::{Attributes, Id, Record},
};
use tracing_subscriber::{
    Layer,
    layer::Context,
    prelude::*,
    registry::{LookupSpan, Registry},
};
use wireframe::{
    client::{FrameCorrelation, MultiplexConfig, multiplex},
    codec::examples::{HotlineFrame, HotlineFrameCodec},
};
use wireframe_testing::TestResult;

#[path = "common/fallible_assertions/check.rs"]
mod fallible_check;
#[path = "common/fallible_assertions/check_eq.rs"]
mod fallible_check_eq;

use fallible_check::check;
use fallible_check_eq::check_eq;

/// Bound every wait so a routing bug fails instead of hanging.
const WAIT: Duration = Duration::from_secs(5);

/// Test-local adapter over the Hotline header's transaction identifier.
#[derive(Clone)]
struct HotlineIds;

impl FrameCorrelation for HotlineIds {
    type Frame = HotlineFrame;
    type Key = u32;

    fn stamp_key(&self, frame: &mut HotlineFrame, key: &u32) { frame.transaction_id = *key; }

    fn reply_key(&self, frame: &HotlineFrame) -> Option<u32> { Some(frame.transaction_id) }
}

/// One recorded span field.
#[derive(Clone, Debug)]
struct FieldRecord {
    /// Span or event name.
    name: String,
    /// Field name and its rendered value.
    field: String,
    /// Field value.
    value: String,
}

/// Shared log of span fields written by the test layer.
type Log = Arc<Mutex<Vec<FieldRecord>>>;

/// Layer that records every span field and event field.
struct FieldLog {
    /// Shared field log.
    log: Log,
}

impl<S> Layer<S> for FieldLog
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    fn on_new_span(&self, attrs: &Attributes<'_>, _id: &Id, _cx: Context<'_, S>) {
        attrs.record(&mut Recorder::new(attrs.metadata().name(), &self.log));
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, cx: Context<'_, S>) {
        let name = cx
            .span(id)
            .map_or_else(String::new, |span| span.metadata().name().to_owned());
        values.record(&mut Recorder::new(&name, &self.log));
    }

    fn on_event(&self, event: &Event<'_>, _cx: Context<'_, S>) {
        event.record(&mut Recorder::new(event.metadata().name(), &self.log));
    }
}

/// Visitor that pushes each field into the shared log.
struct Recorder<'a> {
    /// Name of the span or event.
    name: &'a str,
    /// Shared field log.
    log: &'a Log,
}

impl<'a> Recorder<'a> {
    /// Build a recorder for `name`.
    const fn new(name: &'a str, log: &'a Log) -> Self { Self { name, log } }

    /// Store one field value.
    fn push(&self, field: &Field, value: String) {
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(FieldRecord {
                name: self.name.to_owned(),
                field: field.name().to_owned(),
                value,
            });
    }
}

impl Visit for Recorder<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.push(field, format!("{value:?}"));
    }

    fn record_str(&mut self, field: &Field, value: &str) { self.push(field, value.to_owned()); }

    fn record_u64(&mut self, field: &Field, value: u64) { self.push(field, value.to_string()); }
}

/// Return whether any recorded message contains `expected`.
fn has_message(log: &Log, expected: &str) -> bool {
    log.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .any(|record| record.field == "message" && record.value.contains(expected))
}

/// Return whether `log` holds a field on span `name` equal to `value`.
fn has_field(log: &Log, name: &str, field: &str, value: &str) -> bool {
    log.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .any(|record| record.name == name && record.field == field && record.value == value)
}

#[tokio::test]
async fn spans_record_the_key_and_result() -> TestResult {
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let subscriber = Registry::default().with(FieldLog {
        log: Arc::clone(&log),
    });
    let dispatch = tracing::Dispatch::new(subscriber);
    let _guard = tracing::dispatcher::set_default(&dispatch);

    let (client, _peer) = tokio::io::duplex(4096);
    let (handle, driver) = multiplex(
        client,
        HotlineFrameCodec::new(1024),
        HotlineIds,
        MultiplexConfig::default(),
    );
    let call_handle = handle.clone();
    let call =
        tokio::spawn(async move { call_handle.call_payload(7, Bytes::from_static(b"x")).await });
    timeout(WAIT, async {
        while handle.pending_count() != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    handle.close();
    let driver_task = tokio::spawn(async move { driver.run().await });
    let _settled = timeout(WAIT, call).await??;
    let outcome = timeout(WAIT, driver_task).await??;
    outcome?;

    check(
        has_field(&log, "multiplex_call", "key", "7"),
        "the call span must record its key",
    )?;
    check(
        has_field(&log, "multiplex_call", "result", "err"),
        "the fenced call must record an error result",
    )?;
    check(
        has_field(&log, "multiplex_session", "result", "ok"),
        "the session span must record its result",
    )?;
    Ok(())
}

#[tokio::test]
async fn a_failed_call_records_an_error_result() -> TestResult {
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let subscriber = Registry::default().with(FieldLog {
        log: Arc::clone(&log),
    });
    let dispatch = tracing::Dispatch::new(subscriber);
    let _guard = tracing::dispatcher::set_default(&dispatch);

    let (client, _peer) = tokio::io::duplex(4096);
    let (handle, _driver) = multiplex(
        client,
        HotlineFrameCodec::new(1024),
        HotlineIds,
        MultiplexConfig::default(),
    );
    handle.close();
    let outcome = handle.call_payload(9, Bytes::from_static(b"x")).await;
    check(outcome.is_err(), "the closed session must reject the call")?;

    check_eq(
        has_field(&log, "multiplex_call", "result", "err"),
        true,
        "a rejected call must record an error result",
    )?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_shutdown_timeout_records_an_error_session_result() -> TestResult {
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let subscriber = Registry::default().with(FieldLog {
        log: Arc::clone(&log),
    });
    let dispatch = tracing::Dispatch::new(subscriber);
    let _guard = tracing::dispatcher::set_default(&dispatch);

    let (client, mut peer) = tokio::io::duplex(64);
    let (handle, driver) = multiplex(
        client,
        HotlineFrameCodec::new(1024),
        HotlineIds,
        MultiplexConfig::default(),
    );
    let driver_task = tokio::spawn(driver.run());
    let call_handle = handle.clone();
    let call = tokio::spawn(async move {
        call_handle
            .call_payload(1, Bytes::from(vec![0_u8; 512]))
            .await
    });
    timeout(WAIT, async {
        while handle.pending_count() != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    let mut first_byte = [0_u8; 1];
    timeout(WAIT, peer.read_exact(&mut first_byte)).await??;

    handle.close();
    let outcome = timeout(Duration::from_secs(30), driver_task).await??;
    check(outcome.is_err(), "the shutdown timeout must fail run")?;
    let _settled = timeout(WAIT, call).await??;

    check(
        has_field(&log, "multiplex_session", "result", "err"),
        "a shutdown timeout must record an error session result",
    )?;
    check(
        has_message(&log, "multiplex writer shutdown timed out"),
        "the shutdown timeout must be warned inside the session span",
    )?;
    Ok(())
}
