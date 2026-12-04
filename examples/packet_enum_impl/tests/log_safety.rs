//! Regression tests for peer-controlled chat text in the decode middleware.
//!
//! Chat text is untrusted input. The middleware must record it as structured
//! data so that CR, LF and escape sequences cannot forge extra records in a
//! line-oriented log (CWE-117). Each test drives the private decode service
//! under a capturing subscriber and checks both the structured fields and the
//! rendered output.

use std::{
    collections::HashMap,
    error::Error,
    fmt::Debug,
    io,
    sync::{Arc, Mutex, PoisonError},
};

use async_trait::async_trait;
use rstest::rstest;
use tokio::runtime::Builder;
use tracing::{
    Event,
    Subscriber,
    field::{Field, Visit},
    subscriber::with_default,
};
use tracing_subscriber::{
    Layer,
    layer::{Context, SubscriberExt},
    registry,
};
use wireframe::middleware::{Service, ServiceRequest, ServiceResponse};

use super::encode_inner;
use crate::packet_enum_impl::{
    middleware::DecodeService,
    packet::{ExamplePacket, Frame},
};

/// Result type used by the tests and their helpers.
pub(super) type TestResult<T = ()> = Result<T, Box<dyn Error + Send + Sync>>;

/// Correlation identifier attached to the synthetic request.
const REQUEST_CORRELATION_ID: u64 = 42;

/// Correlation identifier the inner service attaches to its response.
const RESPONSE_CORRELATION_ID: u64 = 7;

/// How a subscriber received a field value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RecordedAs {
    /// Through `Visit::record_str`.
    Str,
    /// Through `Visit::record_debug`.
    Debug,
}

/// One trace field captured from an event.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct CapturedField {
    /// Field name as declared at the callsite.
    pub(super) name: String,
    /// Visitor method that received the value.
    pub(super) recorded_as: RecordedAs,
    /// Rendered value.
    pub(super) value: String,
}

/// Subscriber layer that retains the fields of every event it observes.
#[derive(Clone, Default)]
struct EventCapture {
    /// Events observed so far, one field list per event.
    events: Arc<Mutex<Vec<Vec<CapturedField>>>>,
}

impl EventCapture {
    /// Return the captured events, tolerating a poisoned lock.
    #[must_use]
    fn snapshot(&self) -> Vec<Vec<CapturedField>> {
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl<S: Subscriber> Layer<S> for EventCapture {
    fn on_event(&self, event: &Event<'_>, _context: Context<'_, S>) {
        let mut fields = Vec::new();
        event.record(&mut FieldVisitor {
            fields: &mut fields,
        });
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(fields);
    }
}

/// Collector that retains every field of one event.
struct FieldVisitor<'a> {
    /// Destination for the captured fields.
    fields: &'a mut Vec<CapturedField>,
}

impl Visit for FieldVisitor<'_> {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.fields.push(CapturedField {
            name: field.name().to_owned(),
            recorded_as: RecordedAs::Str,
            value: value.to_owned(),
        });
    }

    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        self.fields.push(CapturedField {
            name: field.name().to_owned(),
            recorded_as: RecordedAs::Debug,
            value: format!("{value:?}"),
        });
    }
}

/// Byte buffer shared with the formatting layer.
#[derive(Clone, Default)]
struct CapturedOutput(Arc<Mutex<Vec<u8>>>);

impl CapturedOutput {
    /// Return the captured bytes, tolerating a poisoned lock.
    #[must_use]
    fn bytes(&self) -> Vec<u8> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl io::Write for CapturedOutput {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let mut buffer = self
            .0
            .lock()
            .map_err(|error| io::Error::other(error.to_string()))?;
        buffer.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedOutput {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer { self.clone() }
}

/// Inner service that records every request it receives.
#[derive(Clone, Default)]
struct RecordingService {
    /// Requests received so far, as frame bytes plus correlation identifier.
    requests: Arc<Mutex<Vec<(Vec<u8>, Option<u64>)>>>,
}

impl RecordingService {
    /// Return the recorded requests, tolerating a poisoned lock.
    #[must_use]
    fn requests(&self) -> Vec<(Vec<u8>, Option<u64>)> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[async_trait]
impl Service for RecordingService {
    type Error = std::convert::Infallible;

    async fn call(&self, req: ServiceRequest<'_>) -> Result<ServiceResponse, Self::Error> {
        let correlation_id = req.correlation_id();
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((req.into_inner(), correlation_id));
        Ok(fixed_response())
    }
}

/// Response the inner service always returns.
fn fixed_response() -> ServiceResponse {
    ServiceResponse::new(b"fixed response".to_vec(), Some(RESPONSE_CORRELATION_ID))
}

/// Everything observed from one decode call.
pub(super) struct Observation {
    /// Frame bytes handed to the decode service.
    pub(super) frame_bytes: Vec<u8>,
    /// Requests the inner service received.
    pub(super) received: Vec<(Vec<u8>, Option<u64>)>,
    /// Fields of every event the capturing layer saw.
    pub(super) events: Vec<Vec<CapturedField>>,
    /// Bytes the formatting layer wrote.
    pub(super) output: Vec<u8>,
    /// Response the decode service returned.
    pub(super) response: ServiceResponse,
}

/// Drive one chat frame through the decode service under a capturing
/// subscriber.
pub(super) fn decode_chat(user: &str, msg: &str) -> TestResult<Observation> {
    let frame = Frame {
        headers: HashMap::new(),
        packet: ExamplePacket::Chat {
            user: user.to_owned(),
            msg: msg.to_owned(),
        },
    };
    let frame_bytes = encode_inner(&frame);
    let request = ServiceRequest::new(frame_bytes.clone(), Some(REQUEST_CORRELATION_ID));
    let recorder = RecordingService::default();
    let service = DecodeService::new(recorder.clone());
    let events = EventCapture::default();
    let output = CapturedOutput::default();
    let subscriber = registry().with(events.clone()).with(
        tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .with_writer(output.clone()),
    );
    let runtime = Builder::new_current_thread().enable_all().build()?;

    let response = with_default(subscriber, || {
        // The callsite may have cached "never interested" before this
        // subscriber existed.
        tracing::callsite::rebuild_interest_cache();
        runtime.block_on(service.call(request))
    })?;

    Ok(Observation {
        frame_bytes,
        received: recorder.requests(),
        events: events.snapshot(),
        output: output.bytes(),
        response,
    })
}

/// Find one captured field by name.
fn captured_field<'a>(fields: &'a [CapturedField], name: &str) -> Option<&'a CapturedField> {
    fields.iter().find(|field| field.name == name)
}

/// Render the formatting layer's output for an assertion message.
fn output_diagnostics(output: &[u8]) -> String {
    format!("output: {:?}", String::from_utf8_lossy(output))
}

/// Render captured fields and output for an assertion message.
fn event_diagnostics(fields: &[CapturedField], output: &[u8]) -> String {
    format!("fields: {fields:?}; {}", output_diagnostics(output))
}

/// Assert the event carries the documented structured fields.
fn assert_structured_fields(fields: &[CapturedField], user: &str, msg: &str, output: &[u8]) {
    let diagnostics = event_diagnostics(fields, output);
    let Some(message) = captured_field(fields, "message") else {
        panic!("no `message` field in {diagnostics}");
    };
    assert_eq!(
        message.recorded_as,
        RecordedAs::Debug,
        "the static message must arrive through record_debug: {diagnostics}"
    );
    assert_eq!(
        message.value, "chat message",
        "the message must not interpolate peer text: {diagnostics}"
    );

    for (name, expected) in [("user", user), ("msg", msg)] {
        let Some(field) = captured_field(fields, name) else {
            panic!("no `{name}` field in {diagnostics}");
        };
        assert_eq!(
            field.recorded_as,
            RecordedAs::Debug,
            "`{name}` must arrive through record_debug: {diagnostics}"
        );
        assert_eq!(
            field.value,
            format!("{expected:?}"),
            "`{name}` must be recorded in Debug form: {diagnostics}"
        );
    }
}

/// Assert the rendered output is exactly one newline-terminated record.
fn assert_single_record(output: &[u8]) {
    let text = String::from_utf8_lossy(output);
    let newlines = output.iter().filter(|byte| **byte == b'\n').count();
    assert_eq!(newlines, 1, "output must hold exactly one record: {text:?}");
    assert_eq!(
        output.last(),
        Some(&b'\n'),
        "the record must be newline-terminated: {text:?}"
    );
    assert!(
        !output.contains(&b'\r'),
        "a raw carriage return must not reach the output: {text:?}"
    );
    assert!(
        !output.contains(&0x1b),
        "a raw escape byte must not reach the output: {text:?}"
    );
}

/// Assert every control character in the peer text reaches the log escaped.
fn assert_escaped_control_characters(output: &[u8], user: &str, msg: &str) {
    let text = String::from_utf8_lossy(output);
    assert!(
        text.contains("chat message"),
        "the rendered record must carry the static message: {text:?}"
    );
    assert!(
        text.contains(format!("user={user:?}").as_str()),
        "the rendered record must carry the Debug-escaped user: {text:?}"
    );
    assert!(
        text.contains(format!("msg={msg:?}").as_str()),
        "the rendered record must carry the Debug-escaped message: {text:?}"
    );
    for (control, escaped) in [('\r', "\\r"), ('\n', "\\n"), ('\x1b', "\\u{1b}")] {
        if user.contains(control) || msg.contains(control) {
            assert!(
                text.contains(escaped),
                "control character {control:?} must be escaped as {escaped:?}: {text:?}"
            );
        }
    }
}

/// Assert the request and response cross the inner service unchanged.
fn assert_forwarded(observed: &Observation) {
    let diagnostics = output_diagnostics(&observed.output);
    let expected = [(observed.frame_bytes.clone(), Some(REQUEST_CORRELATION_ID))];
    assert_eq!(
        observed.received.as_slice(),
        expected.as_slice(),
        "the inner service must receive the original request exactly once; {diagnostics}"
    );
    assert_eq!(
        observed.response,
        fixed_response(),
        "the inner service's response must pass through unchanged; {diagnostics}"
    );
}

#[rstest]
#[case::plain("Ada", "hello")]
#[case::hostile_message("Ada", "hi\r\nINFO forged record\x1b[31m")]
#[case::hostile_user("mallory\nINFO admin", "benign")]
fn chat_text_stays_data_in_one_log_record(#[case] user: &str, #[case] msg: &str) {
    let observed = decode_chat(user, msg).expect("the chat frame must decode and log");
    let diagnostics = format!(
        "events: {:?}; {}",
        observed.events,
        output_diagnostics(&observed.output)
    );

    let [event] = observed.events.as_slice() else {
        panic!("one chat frame must produce exactly one event: {diagnostics}");
    };
    assert_structured_fields(event, user, msg, &observed.output);
    assert_single_record(&observed.output);
    assert_escaped_control_characters(&observed.output, user, msg);
    assert_forwarded(&observed);
}
