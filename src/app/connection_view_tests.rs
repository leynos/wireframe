//! Unit tests for the connection view lent to handlers.

use std::net::SocketAddr;

use rstest::rstest;

use super::ConnectionView;
use crate::session::ConnectionId;

/// State type used to prove the downcast is by exact type.
#[derive(Debug, PartialEq, Eq)]
struct Session(u32);

#[test]
fn detached_view_reports_no_identity_and_no_state() {
    let view = ConnectionView::detached();

    assert_eq!(view.connection_id(), None, "a detached view has no id");
    assert_eq!(view.peer_addr(), None, "a detached view has no peer");
    assert!(
        view.state::<Session>().is_none(),
        "a detached view lends no state"
    );
}

#[test]
fn default_view_is_detached() {
    let view = ConnectionView::default();

    assert_eq!(view.connection_id(), None, "the default view has no id");
    assert!(
        view.state::<()>().is_none(),
        "the default view lends no state"
    );
}

#[test]
fn view_reports_the_identity_it_was_built_with() {
    let peer = SocketAddr::from(([127, 0, 0, 1], 4000));
    let view = ConnectionView::detached()
        .with_connection_id(ConnectionId::new(11))
        .with_peer_addr(Some(peer));

    assert_eq!(
        view.connection_id(),
        Some(ConnectionId::new(11)),
        "the view must report the identifier it was given"
    );
    assert_eq!(
        view.peer_addr(),
        Some(peer),
        "the view must report the peer address it was given"
    );
}

#[test]
fn state_is_lent_by_reference_not_copied() {
    let session = Session(5);
    let view = ConnectionView::detached().with_state(&session);

    let lent = view.state::<Session>();

    assert!(
        lent.is_some_and(|state| std::ptr::eq(state, &raw const session)),
        "the view must lend the caller's value, not a copy of it"
    );
}

/// A wrong type yields nothing, whatever the lent value is.
#[rstest]
#[case::unit(ConnectionView::detached().with_state(&()).state::<Session>().is_none())]
#[case::other_integer(ConnectionView::detached().with_state(&7_u64).state::<u32>().is_none())]
#[case::reference_to_state(
    ConnectionView::detached().with_state(&Session(1)).state::<&Session>().is_none()
)]
fn state_of_another_type_is_absent(#[case] is_absent: bool) {
    assert!(is_absent, "a mismatched state type must not downcast");
}

#[test]
fn lending_state_keeps_the_identity() {
    let session = Session(9);
    let view = ConnectionView::detached()
        .with_connection_id(ConnectionId::new(3))
        .with_state(&session);

    assert_eq!(
        view.connection_id(),
        Some(ConnectionId::new(3)),
        "lending state must not discard the identifier"
    );
    assert_eq!(
        view.state::<Session>(),
        Some(&Session(9)),
        "the lent state must be readable"
    );
}

#[test]
fn copies_of_a_view_lend_the_same_state() {
    let session = Session(2);
    let view = ConnectionView::detached().with_state(&session);
    let copy = view;

    assert_eq!(
        view.state::<Session>(),
        copy.state::<Session>(),
        "a copied view must lend the same value"
    );
}

#[test]
fn debug_output_names_identity_and_hides_state() {
    let secret = String::from("hunter2");
    let view = ConnectionView::detached()
        .with_connection_id(ConnectionId::new(4))
        .with_state(&secret);

    let rendered = format!("{view:?}");

    assert!(
        rendered.contains("has_state: true"),
        "debug output must say state is lent: {rendered}"
    );
    assert!(
        !rendered.contains("hunter2"),
        "debug output must not render the lent state: {rendered}"
    );
}
