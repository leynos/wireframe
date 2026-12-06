//! Regression tests for acknowledgement escaping and validation order.

use std::{
    fmt,
    io::Write,
    ops::Deref,
    sync::{Arc, Mutex},
};

use proptest::prelude::*;
use rstest::{fixture, rstest};
use tracing_subscriber::fmt::MakeWriter;
use wireframe::app::Envelope;

use super::{
    accept_acknowledgement,
    echo_login_contract::{LoginAck, LoginRequest},
};

/// A username carried by the login contract.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Username(String);

impl Username {
    /// Returns the request carrying this username.
    fn request(&self) -> LoginRequest {
        LoginRequest {
            username: self.0.clone(),
        }
    }

    /// Returns the acknowledgement carrying this username.
    fn acknowledgement(&self) -> LoginAck {
        LoginAck {
            username: self.0.clone(),
        }
    }

    /// Returns the Debug rendering used by events and errors.
    fn escaped(&self) -> String { format!("{:?}", self.0) }
}

/// Formatted tracing output captured from one test action.
struct CapturedLog(String);

impl fmt::Display for CapturedLog {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl Deref for CapturedLog {
    type Target = str;

    fn deref(&self) -> &str { &self.0 }
}

/// Selects a stable event message to locate in captured output.
#[derive(Clone, Copy)]
enum LineKind {
    /// The acknowledgement acceptance event.
    Acceptance,
    /// The acknowledgement mismatch event.
    Mismatch,
}

impl LineKind {
    /// Returns the message that identifies this event.
    const fn needle(self) -> &'static str {
        match self {
            Self::Acceptance => "decoded login acknowledgement",
            Self::Mismatch => "login acknowledgement mismatch",
        }
    }
}

/// Matching username cases for the acceptance test.
#[derive(Clone, Copy)]
enum MatchingCase {
    /// A plain guest username.
    Ordinary,
    /// A username containing CR, LF, quote and backslash.
    Hostile,
}

impl MatchingCase {
    /// Returns the username for this case.
    fn username(self) -> Username {
        match self {
            Self::Ordinary => Username("guest".to_owned()),
            Self::Hostile => Username("a\r\n\"\\b".to_owned()),
        }
    }
}

/// Mismatched username pairs for the rejection test.
#[derive(Clone, Copy)]
enum MismatchCase {
    /// CR, LF, quote and backslash in both usernames.
    EmbeddedQuoteAndBackslash,
    /// Line breaks and quoting in both usernames.
    LineBreaksWithQuoting,
}

impl MismatchCase {
    /// Returns the requested username for this case.
    fn sent(self) -> Username {
        match self {
            Self::EmbeddedQuoteAndBackslash => Username("a\r\n\"\\b".to_owned()),
            Self::LineBreaksWithQuoting => Username("evil\r\n\"\\admin".to_owned()),
        }
    }

    /// Returns the acknowledged username for this case.
    fn received(self) -> Username {
        match self {
            Self::EmbeddedQuoteAndBackslash => Username("x\r\n\"\\y".to_owned()),
            Self::LineBreaksWithQuoting => Username("evil\r\n\"\\root".to_owned()),
        }
    }
}

/// Writer that appends formatted tracing output to a shared buffer.
#[derive(Clone, Debug)]
struct CaptureWriter {
    buffer: Arc<Mutex<Vec<u8>>>,
}

impl CaptureWriter {
    /// Creates a writer that appends to `buffer`.
    fn new(buffer: Arc<Mutex<Vec<u8>>>) -> Self { Self { buffer } }
}

impl Write for CaptureWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.buffer
            .lock()
            .map_err(|error| std::io::Error::other(error.to_string()))?
            .extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
}

impl<'writer> MakeWriter<'writer> for CaptureWriter {
    type Writer = Self;

    fn make_writer(&'writer self) -> Self::Writer { self.clone() }
}

/// Runs `action` under a subscriber that captures formatted output.
fn capture_output<R>(action: impl FnOnce() -> R) -> (R, CapturedLog) {
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .with_writer(CaptureWriter::new(Arc::clone(&buffer)))
        .finish();
    let outcome = tracing::subscriber::with_default(subscriber, action);
    let captured = buffer.lock().expect("captured tracing buffer");
    let text = String::from_utf8_lossy(&captured).into_owned();
    (outcome, CapturedLog(text))
}

/// Returns the only captured line containing `kind`'s message.
fn single_line<'log>(log: &'log CapturedLog, kind: LineKind) -> &'log str {
    let needle = kind.needle();
    let mut matching = log.lines().filter(|line| line.contains(needle));
    let first = matching
        .next()
        .unwrap_or_else(|| panic!("expected a line containing {needle:?}\n{log}"));
    assert!(
        matching.next().is_none(),
        "expected exactly one line containing {needle:?}\n{log}"
    );
    first
}

/// Asserts that a single-event capture cannot forge extra lines.
fn assert_single_event_line(log: &CapturedLog) {
    assert!(
        !log.contains('\r'),
        "the output must not contain a raw carriage return\n{log}"
    );
    assert_eq!(
        log.matches('\n').count(),
        1,
        "one event must occupy exactly one line\n{log}"
    );
}

/// Builds the expected mismatch message with both usernames escaped.
fn expected_mismatch(login: &LoginRequest, ack: &LoginAck) -> String {
    format!(
        concat!(
            "login acknowledgement mismatch: sent {:?}, ",
            "received {:?}"
        ),
        login.username, ack.username
    )
}

/// Provides an acknowledgement envelope with a known correlation ID.
#[fixture]
fn acknowledgement_response() -> Envelope { Envelope::new(1, Some(42), Vec::new()) }

/// A matching acknowledgement is accepted and logged exactly once.
#[rstest]
#[case::ordinary(MatchingCase::Ordinary)]
#[case::hostile(MatchingCase::Hostile)]
fn matching_acknowledgement_is_accepted_and_logged(
    acknowledgement_response: Envelope,
    #[case] case: MatchingCase,
) {
    let username = case.username();
    let login = username.request();
    let ack = username.acknowledgement();

    let (outcome, output) =
        capture_output(|| accept_acknowledgement(&acknowledgement_response, &login, &ack));

    assert!(
        outcome.is_ok(),
        "a matching acknowledgement must be accepted: {outcome:?}"
    );
    let acceptance = single_line(&output, LineKind::Acceptance);
    assert!(
        acceptance.contains(&format!("username={}", username.escaped())),
        "the username must be Debug-formatted\n{output}"
    );
    assert!(
        acceptance.contains("correlation_id=Some(42)"),
        "the correlation ID must be logged\n{output}"
    );
    assert!(
        !output.contains("login acknowledgement mismatch"),
        "a matching acknowledgement must not log a mismatch\n{output}"
    );
    assert_single_event_line(&output);
}

/// A rejected acknowledgement is escaped and never logged as accepted.
#[rstest]
#[case::embedded_quote_and_backslash(MismatchCase::EmbeddedQuoteAndBackslash)]
#[case::line_breaks_with_quoting(MismatchCase::LineBreaksWithQuoting)]
fn mismatched_acknowledgement_is_rejected_before_logging(
    acknowledgement_response: Envelope,
    #[case] case: MismatchCase,
) {
    let sent = case.sent();
    let received = case.received();
    let login = sent.request();
    let ack = received.acknowledgement();

    let (outcome, output) =
        capture_output(|| accept_acknowledgement(&acknowledgement_response, &login, &ack));

    let error = outcome.expect_err("a mismatched acknowledgement must be rejected");
    assert_eq!(
        error.to_string(),
        expected_mismatch(&login, &ack),
        "both usernames must be escaped in the returned error"
    );
    let mismatch = single_line(&output, LineKind::Mismatch);
    assert!(
        mismatch.contains(&format!("sent={}", sent.escaped())),
        "the rejected request username must be Debug-formatted\n{output}"
    );
    assert!(
        mismatch.contains(&format!("received={}", received.escaped())),
        "the rejected acknowledgement username must be Debug-formatted\n{output}"
    );
    assert!(
        !output.contains("decoded login acknowledgement"),
        "a rejected acknowledgement must not log acceptance\n{output}"
    );
    assert!(
        output.contains(r"\r\n"),
        "CR and LF must appear as escape sequences\n{output}"
    );
    assert!(
        output.contains(r#"\""#),
        "double quotes must be escaped\n{output}"
    );
    assert!(
        output.contains(r"\\"),
        "backslashes must be escaped\n{output}"
    );
    assert_single_event_line(&output);
}

/// The exact mismatch message for CR, LF, quote and backslash payloads.
#[test]
fn mismatch_error_uses_debug_escaping() {
    let login = Username("a\r\n\"\\b".to_owned()).request();
    let ack = Username("x\r\n\"\\y".to_owned()).acknowledgement();

    let error = super::validate_acknowledgement(&login, &ack)
        .expect_err("a mismatched acknowledgement must be rejected");

    assert_eq!(
        error.to_string(),
        concat!(
            "login acknowledgement mismatch: sent \"a\\r\\n\\\"\\\\b\", ",
            "received \"x\\r\\n\\\"\\\\y\""
        ),
        "the error must escape both usernames"
    );
}

/// Generates arbitrary usernames for property tests.
fn username_strategy() -> impl Strategy<Value = Username> { any::<String>().prop_map(Username) }

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 64,
        ..ProptestConfig::default()
    })]

    /// Any matching username is accepted and logged as one escaped line.
    #[test]
    fn any_matching_username_is_logged_on_one_line(username in username_strategy()) {
        let response = Envelope::new(1, Some(42), Vec::new());
        let login = username.request();
        let ack = username.acknowledgement();
        let (outcome, output) =
            capture_output(|| accept_acknowledgement(&response, &login, &ack));

        prop_assert!(outcome.is_ok(), "a matching acknowledgement was rejected");
        prop_assert!(
            output.contains(&format!("username={}", username.escaped())),
            "the escaped username was missing: {}",
            output
        );
        prop_assert!(
            !output.contains('\r'),
            "a raw carriage return reached the log: {}",
            output
        );
        prop_assert_eq!(
            output.matches('\n').count(),
            1,
            "the event must occupy one line: {}",
            output
        );
    }

    /// Any mismatched pair is rejected without an acceptance event.
    #[test]
    fn any_mismatch_is_rejected_with_debug_escaping(
        sent in username_strategy(),
        received in username_strategy(),
    ) {
        prop_assume!(sent != received);
        let response = Envelope::new(1, Some(42), Vec::new());
        let login = sent.request();
        let ack = received.acknowledgement();
        let (outcome, output) =
            capture_output(|| accept_acknowledgement(&response, &login, &ack));

        let error = outcome.expect_err("a mismatch must be rejected");
        prop_assert_eq!(
            error.to_string(),
            expected_mismatch(&login, &ack),
            "the mismatch error must escape both usernames"
        );
        prop_assert!(
            !output.contains("decoded login acknowledgement"),
            "a rejected acknowledgement must not log acceptance: {}",
            output
        );
        prop_assert!(
            !output.contains('\r'),
            "a raw carriage return reached the log: {}",
            output
        );
        prop_assert_eq!(
            output.matches('\n').count(),
            1,
            "the event must occupy one line: {}",
            output
        );
    }
}
