//! Integration tests for protocol hooks on application handler responses.
//!
//! These tests prove that a [`WireframeProtocol`] installed with
//! `with_protocol` observes, and can mutate, every response frame produced by
//! `WireframeApp` handlers on both the prepared and unprepared connection
//! paths.
#![cfg(not(loom))]
#![forbid(unsafe_code)]
#![recursion_limit = "256"]

// The prepared-app drive future nests deeply enough that the pinned nightly
// used for the dylint gate overflows the default query-depth limit while
// computing the layout of the async test bodies below. The compiler
// recommends a higher limit for this crate.

use std::sync::{
    Arc,
    Mutex,
    atomic::{AtomicUsize, Ordering},
};

use bytes::Bytes;
use rstest::rstest;
use tokio_util::codec::LengthDelimitedCodec;
use wireframe::{
    app::{Envelope, Handler},
    hooks::{ConnectionContext, WireframeProtocol},
    serializer::{BincodeSerializer, Serializer},
    session::ConnectionId,
};
use wireframe_testing::{
    TestResult,
    decode_frames,
    drive_with_frames,
    encode_frame,
    prepare_and_drive_with_frames,
};

/// Application type using the default length-delimited codec (`Bytes` frames).
type ResponseApp = wireframe::app::WireframeApp<BincodeSerializer, (), Envelope>;

/// Marker appended to application responses by the test protocol.
const APP_MARKER: u8 = 0xb7;

/// Protocol whose `before_send` marks every outbound `Bytes` frame.
struct ResponseMarkerProtocol {
    /// Number of frames the hook has observed.
    calls: Arc<AtomicUsize>,
}

impl WireframeProtocol for ResponseMarkerProtocol {
    type Frame = Bytes;
    type ProtocolError = ();

    /// Append [`APP_MARKER`] to every outbound frame and count the call.
    fn before_send(&self, frame: &mut Self::Frame, _ctx: &mut ConnectionContext) {
        let mut bytes = frame.to_vec();
        bytes.push(APP_MARKER);
        *frame = Bytes::from(bytes);
        self.calls.fetch_add(1, Ordering::SeqCst);
    }
}

/// Connection identifiers observed by each response hook.
///
/// The recorder is shared with the test so the assertions can compare the
/// identifier from `before_send` with the one from `on_command_end`.
#[derive(Default)]
struct ConnectionRecorder {
    /// Identifiers seen by `before_send`, in call order.
    sent: Mutex<Vec<Option<ConnectionId>>>,
    /// Identifiers seen by `on_command_end`, in call order.
    ended: Mutex<Vec<Option<ConnectionId>>>,
}

impl ConnectionRecorder {
    /// Record the identifier observed by `before_send`.
    fn record_sent(&self, ctx: &ConnectionContext) {
        self.sent
            .lock()
            .expect("connection recorder poisoned")
            .push(ctx.connection_id());
    }

    /// Record the identifier observed by `on_command_end`.
    fn record_ended(&self, ctx: &ConnectionContext) {
        self.ended
            .lock()
            .expect("connection recorder poisoned")
            .push(ctx.connection_id());
    }
}

/// Protocol that records the context each response hook receives.
struct ContextRecordingProtocol {
    /// Shared recorder the test reads back.
    recorder: Arc<ConnectionRecorder>,
}

impl WireframeProtocol for ContextRecordingProtocol {
    type Frame = Bytes;
    type ProtocolError = ();

    fn before_send(&self, _frame: &mut Self::Frame, ctx: &mut ConnectionContext) {
        self.recorder.record_sent(ctx);
    }

    fn on_command_end(&self, ctx: &mut ConnectionContext) { self.recorder.record_ended(ctx); }
}

/// Handler that accepts an envelope and returns an empty response payload.
fn echo_handler() -> Handler<Envelope> { Arc::new(|_env: &Envelope, _| Box::pin(async {})) }

/// Build an app that routes [`echo_handler`] through a marking protocol.
fn marked_app(calls: &Arc<AtomicUsize>) -> TestResult<ResponseApp> {
    let app = ResponseApp::new()?
        .route(1, echo_handler())?
        .with_protocol(ResponseMarkerProtocol {
            calls: Arc::clone(calls),
        });
    Ok(app)
}

/// Assert that every observed response is marked and the hook ran `expected`
/// times.
///
/// Takes already-decoded payloads so this helper stays assertion-only; a
/// `Result`-returning helper would trip `clippy::panic_in_result_fn`.
fn assert_marked_responses(
    payloads: &[Vec<u8>],
    calls: &Arc<AtomicUsize>,
    expected: usize,
    path: &str,
) {
    let expected_payloads = vec![Vec::<u8>::new(); expected];
    assert_eq!(
        payloads,
        expected_payloads.as_slice(),
        "{path}: every response should carry the protocol marker"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        expected,
        "{path}: before_send should run once per response"
    );
}

/// Encode one request envelope into a length-delimited frame.
fn request_frame(id: u32) -> TestResult<Vec<u8>> {
    let payload = BincodeSerializer.serialize(&Envelope::new(id, Some(7), Vec::new()))?;
    let mut codec = LengthDelimitedCodec::builder()
        .max_frame_length(1024)
        .new_codec();
    Ok(encode_frame(&mut codec, payload)?)
}

/// Decode response frames, stripping the protocol marker from each payload.
fn decode_marked_payloads(bytes: &[u8]) -> TestResult<Vec<Vec<u8>>> {
    decode_frames(bytes)?
        .into_iter()
        .map(|frame| {
            let Some((&marker, payload)) = frame.split_last() else {
                return Err("response frame was empty".into());
            };
            if marker != APP_MARKER {
                return Err(
                    format!("response frame missing protocol marker: got {marker:#04x}").into(),
                );
            }
            let (envelope, consumed) = BincodeSerializer.deserialize::<Envelope>(payload)?;
            if consumed != payload.len() {
                return Err("trailing bytes after response envelope".into());
            }
            Ok(envelope.payload_bytes().to_vec())
        })
        .collect()
}

/// The prepared connection path marks every handler response.
#[rstest]
#[tokio::test]
async fn prepared_app_runs_before_send_for_handler_responses() -> TestResult<()> {
    let calls = Arc::new(AtomicUsize::new(0));
    let app = marked_app(&calls)?;

    let bytes = prepare_and_drive_with_frames(app, vec![request_frame(1)?]).await?;

    let payloads = decode_marked_payloads(&bytes)?;
    assert_marked_responses(&payloads, &calls, 1, "prepared path");
    Ok(())
}

/// The unprepared compatibility path marks every handler response.
#[rstest]
#[tokio::test]
async fn unprepared_app_runs_before_send_for_handler_responses() -> TestResult<()> {
    let calls = Arc::new(AtomicUsize::new(0));
    let app = marked_app(&calls)?;

    let bytes = drive_with_frames(app, vec![request_frame(1)?]).await?;

    let payloads = decode_marked_payloads(&bytes)?;
    assert_marked_responses(&payloads, &calls, 1, "unprepared path");
    Ok(())
}

/// Repeated responses on one connection each run `before_send`.
#[rstest]
#[tokio::test]
async fn before_send_runs_for_every_response_on_one_connection() -> TestResult<()> {
    let calls = Arc::new(AtomicUsize::new(0));
    let app = marked_app(&calls)?;

    let bytes =
        prepare_and_drive_with_frames(app, vec![request_frame(1)?, request_frame(1)?]).await?;

    let payloads = decode_marked_payloads(&bytes)?;
    assert_marked_responses(&payloads, &calls, 2, "same connection");
    Ok(())
}

/// Without an installed protocol the response frame stays unmarked.
#[rstest]
#[tokio::test]
async fn responses_without_a_protocol_are_not_marked() -> TestResult<()> {
    let app = ResponseApp::new()?.route(1, echo_handler())?;

    let bytes = prepare_and_drive_with_frames(app, vec![request_frame(1)?]).await?;

    let frames = decode_frames(&bytes)?;
    let [frame] = frames.as_slice() else {
        return Err(format!("expected one response frame, got {}", frames.len()).into());
    };
    let (envelope, consumed) = BincodeSerializer.deserialize::<Envelope>(frame)?;
    assert_eq!(
        consumed,
        frame.len(),
        "no protocol marker should be appended without a protocol"
    );
    assert_eq!(envelope.payload_bytes(), []);
    Ok(())
}

/// Completion hooks observe the same connection as the sending hook.
///
/// The pipeline owns the connection context, so a hook that runs outside the
/// codec driver must still see the identifier assigned at connection setup
/// rather than a freshly built empty context.
#[rstest]
#[tokio::test]
async fn completion_hooks_observe_the_connection_context() -> TestResult<()> {
    let recorder = Arc::new(ConnectionRecorder::default());
    let app =
        ResponseApp::new()?
            .route(1, echo_handler())?
            .with_protocol(ContextRecordingProtocol {
                recorder: Arc::clone(&recorder),
            });

    let _ = prepare_and_drive_with_frames(app, vec![request_frame(1)?]).await?;

    let sent = recorder.sent.lock().expect("connection recorder poisoned");
    let ended = recorder.ended.lock().expect("connection recorder poisoned");
    assert!(!sent.is_empty(), "before_send should observe the response");
    assert_eq!(
        *sent, *ended,
        "on_command_end must observe the same connection as before_send"
    );
    assert!(
        sent.iter().all(Option::is_some),
        "a prepared connection should have an identifier: {sent:?}"
    );
    Ok(())
}
