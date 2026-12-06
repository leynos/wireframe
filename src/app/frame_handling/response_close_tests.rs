//! The close a delivered reply applies, including after a replacement.
//!
//! Middleware can replace a handler's response, which discards its deferred
//! body. The handler's close must still apply, with the deadline it stated.

use tokio::time::Instant;

use super::{response::effective_reply_close, response_close::ReplyClose};
use crate::close::CloseMode;

/// The close a delivered reply asks for wins over the handler's.
#[test]
fn a_delivered_close_wins() {
    let started = Instant::now();
    let finished = started + std::time::Duration::from_secs(1);
    let handler = Some((
        CloseMode::Immediate,
        started + std::time::Duration::from_secs(9),
    ));
    let close = effective_reply_close(
        Some(CloseMode::graceful(std::time::Duration::from_secs(5))),
        handler,
        Some(started),
        finished,
    );
    assert_eq!(
        close.mode(),
        Some(CloseMode::graceful(std::time::Duration::from_secs(5)))
    );
    assert_eq!(close.started(), started);
}

/// A replacement discards the body, not the handler's immediate close.
#[test]
fn a_replacement_keeps_the_handlers_immediate_close() {
    let started = Instant::now();
    let finished = started + std::time::Duration::from_secs(1);
    let close = effective_reply_close(
        None,
        Some((CloseMode::Immediate, started)),
        Some(started),
        finished,
    );
    assert_eq!(close.mode(), Some(CloseMode::Immediate));
    assert_eq!(close.started(), started);
}

/// A replacement keeps the handler's graceful close and its deadline.
#[test]
fn a_replacement_keeps_the_handlers_graceful_deadline() {
    let started = Instant::now();
    let finished = started + std::time::Duration::from_secs(1);
    let deadline = std::time::Duration::from_secs(5);
    let close = effective_reply_close(
        None,
        Some((CloseMode::graceful(deadline), started)),
        Some(started),
        finished,
    );
    assert_eq!(close.mode(), Some(CloseMode::graceful(deadline)));
    assert_eq!(close.started(), started);
}

/// With no close anywhere, delivery is plain and starts at the chain's end.
#[test]
fn no_close_uses_the_completion_instant() {
    let finished = Instant::now();
    let close = effective_reply_close(None, None, None, finished);
    assert_eq!(close.mode(), None);
    assert_eq!(close.started(), finished);
}

#[test]
fn the_helper_is_constructible_from_a_delivered_mode() {
    let close = ReplyClose::new(None, Instant::now());
    assert_eq!(close.mode(), None);
}
