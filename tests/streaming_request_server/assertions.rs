//! Assertion helpers for the streaming request-body integration tests.
//!
//! These are free functions because a scenario returns a `Result`, and
//! `clippy::panic_in_result_fn` rejects an `assert!` inside such a function.

use std::io;

/// Assert a reply frame carried the expected payload.
pub(crate) fn assert_payload(actual: &[u8], expected: &[u8], expectation: &str) {
    assert_eq!(actual, expected, "{expectation}");
}

/// Assert the handler received exactly `expected`, one chunk at a time.
pub(crate) fn assert_chunks(actual: &[Vec<u8>], expected: &[Vec<u8>], expectation: &str) {
    assert_eq!(actual, expected, "{expectation}");
}

/// Assert the handler received a body equal to `expected` across its chunks.
pub(crate) fn assert_body(actual: &[Vec<u8>], expected: &[u8], expectation: &str) {
    assert_eq!(actual.concat(), expected, "{expectation}");
}

/// Assert the handler observed the truncated body.
pub(crate) fn assert_truncated(kind: Option<io::ErrorKind>) {
    assert_eq!(
        kind,
        Some(io::ErrorKind::UnexpectedEof),
        "the handler should observe the truncated body"
    );
}

/// Assert the server sent no reply frame.
pub(crate) fn assert_no_reply(has_reply: bool) {
    assert!(!has_reply, "an errored body sends no streaming reply");
}

/// Assert the peer was still blocked when its observation window closed.
///
/// The assertions in this module are free functions rather than statements in
/// the scenarios because a scenario returns a `Result`: a failure there must be
/// reported as an error, and `clippy::panic_in_result_fn` (denied here) rejects
/// an `assert!` inside such a function.
pub(crate) fn assert_blocked(blocked: bool, detail: &dyn std::fmt::Debug) {
    assert!(
        blocked,
        "a stalled handler must stop the connection reading, so the peer cannot finish sending: \
         {detail:?}"
    );
}

/// Assert the parked message was not answered while another body was live.
pub(crate) fn assert_not_answered_early(has_reply: bool) {
    assert!(
        !has_reply,
        "a message parked behind a live body must not be answered before it ends"
    );
}

/// Assert two counts match, reporting `expectation` on failure.
pub(crate) fn assert_count(actual: usize, expected: usize, expectation: &str) {
    assert_eq!(actual, expected, "{expectation}");
}
