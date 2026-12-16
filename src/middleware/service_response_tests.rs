//! Unit tests for the deferred response body on `ServiceResponse`.
//!
//! A response route stores its body out of band so middleware can inspect the
//! frame bytes without owning a live stream. These tests pin the resulting
//! contract: clones share one take-once slot, equality and `Debug` ignore the
//! body, mutating the frame never rewrites the streamed frames, and the close
//! a handler asked for is recorded whichever wrapper is outermost so a
//! middleware replacement cannot drop it.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use tokio::time::Instant;

use super::service_response::{DeferredBody, DeferredSlot, ServiceResponse};
use crate::{app::Envelope, close::CloseMode, hooks::ErasedProtocolError, response::Response};

/// One reply frame, so the compositions below are easy to read.
fn reply() -> Response<Envelope, ErasedProtocolError> {
    Response::Single(Envelope::new(1, None, vec![9]))
}

/// One follow-up frame with no correlation of its own.
fn follow_up() -> Envelope { Envelope::new(2, None, vec![7]) }

/// Build a deferred slot holding one multi-frame response.
fn deferred_body() -> DeferredBody {
    Arc::new(Mutex::new(Some(Response::Vec(vec![Envelope::new(
        1,
        None,
        vec![9],
    )]))))
}

/// Clones share the slot, so the first consumer takes the body exactly once.
#[test]
fn clones_share_the_deferred_body_and_take_it_once() {
    let response = ServiceResponse::with_deferred(Vec::new(), Some(3), deferred_body());
    let clone = response.clone();

    assert!(
        response.take_deferred().is_some(),
        "the first consumer takes the body"
    );
    assert!(
        clone.take_deferred().is_none(),
        "a clone sees the body already taken"
    );
    assert!(
        response.take_deferred().is_none(),
        "the body is taken exactly once"
    );
}

/// Equality compares the frame bytes and correlation id, not the body.
#[test]
fn equality_ignores_the_deferred_body() {
    let with_body = ServiceResponse::with_deferred(vec![1, 2], Some(3), deferred_body());
    let without_body = ServiceResponse::new(vec![1, 2], Some(3));

    assert_eq!(
        with_body, without_body,
        "the deferred body must be excluded from equality"
    );
    assert_ne!(
        with_body,
        ServiceResponse::new(vec![1, 2], Some(4)),
        "the correlation id must still be compared"
    );
}

/// `Debug` reports that a body is present without rendering its contents.
#[test]
fn debug_reports_body_presence_without_its_contents() {
    let with_body = ServiceResponse::with_deferred(Vec::new(), None, deferred_body());
    let without_body = ServiceResponse::new(Vec::new(), None);

    let rendered = format!("{with_body:?}");
    assert!(
        rendered.contains("has_deferred_body: true"),
        "a present body must be reported: {rendered}"
    );
    assert!(
        !rendered.contains("Envelope"),
        "the body's contents must not be rendered: {rendered}"
    );
    assert!(
        format!("{without_body:?}").contains("has_deferred_body: false"),
        "an absent body must be reported"
    );
}

/// Editing the frame bytes must not reach the streamed frames.
#[test]
fn frame_mutation_does_not_change_the_deferred_body() {
    let mut response = ServiceResponse::with_deferred(Vec::new(), None, deferred_body());
    response.frame_mut().push(b'!');

    let body = response.take_deferred().expect("the body is still present");
    match body {
        Response::Vec(frames) => {
            assert_eq!(frames.len(), 1, "the body keeps its own frames");
            let frame = frames.first().expect("the body holds one frame");
            assert_eq!(
                frame.payload,
                vec![9],
                "the streamed frame must be unaffected by a frame edit"
            );
        }
        _ => panic!("unexpected response variant"),
    }
}

/// A response built without a route body has nothing to take.
#[test]
fn a_fresh_response_has_no_deferred_body() {
    let response = ServiceResponse::new(vec![1], Some(2));

    assert!(
        response.take_deferred().is_none(),
        "only a response route installs a deferred body"
    );
}

/// Publication records the instant the caller supplies.
#[test]
fn publish_at_records_the_given_instant() {
    let slot = DeferredSlot::new();
    let now = Instant::now();
    let response = Response::Single(Envelope::new(1, None, vec![9]));

    let ticket = slot.publish_at(response, now);
    let entry = slot.take_published(ticket);

    assert_eq!(entry.started, Some(now));
    assert!(entry.body.is_some(), "the published body is taken once");
}

/// Both wrapper orders record the close, so middleware replacement keeps it.
///
/// A handler may apply the close inside a composition
/// (`reply.close_after(..).with_follow_ups(..)`) or outside it
/// (`reply.with_follow_ups(..).close_after(..)`). The slot is the only place
/// that sees the close while middleware still runs, so it must record it for
/// either order; otherwise a middleware that replaces the body drops the
/// handler's close silently.
#[rstest::rstest]
#[case::close_inside(CloseMode::Immediate, true)]
#[case::close_outside(CloseMode::Immediate, false)]
#[case::graceful_inside(CloseMode::graceful(Duration::from_secs(5)), true)]
#[case::graceful_outside(CloseMode::graceful(Duration::from_secs(5)), false)]
fn published_close_survives_either_wrapper_order(#[case] mode: CloseMode, #[case] inside: bool) {
    let composed = if inside {
        reply().close_after(mode).with_follow_ups([follow_up()])
    } else {
        reply().with_follow_ups([follow_up()]).close_after(mode)
    };
    let slot = DeferredSlot::new();

    let ticket = slot.publish_at(composed, Instant::now());
    let entry = slot.take_published(ticket);

    assert_eq!(
        entry.close,
        Some(mode),
        "the handler's close must be recorded whichever wrapper is outermost"
    );
}

/// A replaced body still carries the recorded close.
///
/// This is the defect the slot exists to prevent: middleware takes the body,
/// builds its own response, and only the recorded close remembers what the
/// handler asked for.
#[test]
fn a_replaced_body_keeps_the_handler_close() {
    let mode = CloseMode::graceful(Duration::from_secs(2));
    let slot = DeferredSlot::new();
    let ticket = slot.publish_at(
        reply().with_follow_ups([follow_up()]).close_after(mode),
        Instant::now(),
    );

    let taken = slot.take_published(ticket);
    let _replacement: Response<Envelope, ErasedProtocolError> =
        Response::Single(Envelope::new(1, None, vec![1]));

    assert!(taken.body.is_some(), "the handler body is taken first");
    assert_eq!(
        taken.close,
        Some(mode),
        "the close outlives the body it was copied from"
    );
}

/// A composition without a close records none.
#[test]
fn a_composition_without_a_close_records_none() {
    let slot = DeferredSlot::new();

    let ticket = slot.publish_at(reply().with_follow_ups([follow_up()]), Instant::now());
    let entry = slot.take_published(ticket);

    assert_eq!(entry.close, None, "no close was requested");
}
