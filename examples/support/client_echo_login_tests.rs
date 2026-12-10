//! Regression tests for acknowledgement escaping, mismatch rejection, and
//! validation order in the client_echo_login example.
//!
//! Capture formatted tracing output in memory, then assert with rstest cases
//! and fixtures and with proptest properties over arbitrary matching and
//! mismatched usernames.
//!
//! This file is the `tests` child module of `examples/client_echo_login.rs`,
//! included through `#[path]`. It exercises `accept_acknowledgement` and
//! `validate_acknowledgement` from the parent and uses the `LoginAck` and
//! `LoginRequest` types from the `echo_login_contract` support module.

#[path = "client_echo_login_capture.rs"]
mod capture;

use proptest::prelude::*;
use rstest::{fixture, rstest};
use wireframe::{app::Envelope, correlation::CorrelatableFrame};

use self::capture::{CapturedLog, capture_output};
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

/// Selects a stable event message to locate in captured output.
#[derive(Clone, Copy, Debug)]
enum LineKind {
    /// The acknowledgement acceptance event.
    Acceptance,
    /// The acknowledgement mismatch event.
    Mismatch,
}

impl LineKind {
    /// Returns the message that identifies this event.
    const fn message(self) -> &'static str {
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
    /// The acceptance message used as the acknowledged username, which must
    /// not be mistaken for an acceptance event.
    AcceptanceMessageAsUsername,
}

impl MismatchCase {
    /// Returns the requested username for this case.
    fn sent(self) -> Username {
        match self {
            Self::EmbeddedQuoteAndBackslash => Username("a\r\n\"\\b".to_owned()),
            Self::LineBreaksWithQuoting => Username("evil\r\n\"\\admin".to_owned()),
            Self::AcceptanceMessageAsUsername => Username("guest".to_owned()),
        }
    }

    /// Returns the acknowledged username for this case.
    fn received(self) -> Username {
        match self {
            Self::EmbeddedQuoteAndBackslash => Username("x\r\n\"\\y".to_owned()),
            Self::LineBreaksWithQuoting => Username("evil\r\n\"\\root".to_owned()),
            Self::AcceptanceMessageAsUsername => {
                Username("decoded login acknowledgement".to_owned())
            }
        }
    }
}

/// Returns whether `line` carries `kind`'s message as its event message.
fn has_event_message(line: &str, kind: LineKind) -> bool {
    line.strip_prefix(kind.message())
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
}

/// Iterates over captured lines whose event message is `kind`'s message.
fn event_lines<'log>(log: &'log CapturedLog, kind: LineKind) -> impl Iterator<Item = &'log str> {
    log.lines()
        .filter(move |line| has_event_message(line, kind))
}

/// Returns the only captured line carrying `kind`'s event message.
fn single_line<'log>(log: &'log CapturedLog, kind: LineKind) -> &'log str {
    let message = kind.message();
    let mut matching = event_lines(log, kind);
    let first = matching
        .next()
        .unwrap_or_else(|| panic!("expected a {message:?} event\n{log}"));
    assert!(
        matching.next().is_none(),
        "expected exactly one {message:?} event\n{log}"
    );
    first
}

/// Asserts that the capture contains no line carrying `kind`'s event message.
fn assert_no_event(log: &CapturedLog, kind: LineKind) {
    assert!(
        event_lines(log, kind).next().is_none(),
        "unexpected {:?} event\n{log}",
        kind.message()
    );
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
fn expected_mismatch(response: &Envelope, login: &LoginRequest, ack: &LoginAck) -> String {
    format!(
        concat!(
            "login acknowledgement mismatch: sent {:?}, ",
            "received {:?}, correlation_id {:?}"
        ),
        login.username,
        ack.username,
        response.correlation_id()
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
    assert_no_event(&output, LineKind::Mismatch);
    assert_single_event_line(&output);
}

/// A rejected acknowledgement is escaped and never logged as accepted.
#[rstest]
#[case::embedded_quote_and_backslash(MismatchCase::EmbeddedQuoteAndBackslash)]
#[case::line_breaks_with_quoting(MismatchCase::LineBreaksWithQuoting)]
#[case::acceptance_message_as_username(MismatchCase::AcceptanceMessageAsUsername)]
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
        expected_mismatch(&acknowledgement_response, &login, &ack),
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
        mismatch.contains("correlation_id=Some(42)"),
        "the mismatch event must keep the correlation ID\n{output}"
    );
    assert_no_event(&output, LineKind::Acceptance);
    assert_single_event_line(&output);
}

/// The exact mismatch message for CR, LF, quote and backslash payloads.
#[test]
fn mismatch_error_uses_debug_escaping() {
    let login = Username("a\r\n\"\\b".to_owned()).request();
    let ack = Username("x\r\n\"\\y".to_owned()).acknowledgement();
    let response = Envelope::new(1, Some(42), Vec::new());

    let (outcome, output) = capture_output(|| accept_acknowledgement(&response, &login, &ack));
    let error = outcome.expect_err("a mismatched acknowledgement must be rejected");

    assert_eq!(
        error.to_string(),
        concat!(
            "login acknowledgement mismatch: sent \"a\\r\\n\\\"\\\\b\", ",
            "received \"x\\r\\n\\\"\\\\y\", correlation_id Some(42)"
        ),
        "the error must escape both usernames"
    );
    assert!(
        output.contains("correlation_id=Some(42)"),
        "the mismatch event must keep the correlation ID\n{output}"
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
    assert_no_event(&output, LineKind::Acceptance);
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
            expected_mismatch(&response, &login, &ack),
            "the mismatch error must escape both usernames"
        );
        assert_no_event(&output, LineKind::Acceptance);
        let mismatch = single_line(&output, LineKind::Mismatch);
        prop_assert!(
            mismatch.contains("correlation_id=Some(42)"),
            "the mismatch event must keep the correlation ID: {}",
            output
        );
        prop_assert!(
            mismatch.contains(&format!("sent={}", sent.escaped())),
            "the mismatch event must escape the sent username: {}",
            output
        );
        prop_assert!(
            mismatch.contains(&format!("received={}", received.escaped())),
            "the mismatch event must escape the received username: {}",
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
