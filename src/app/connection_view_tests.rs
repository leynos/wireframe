//! Unit tests for the connection view lent to handlers.
//!
//! The view is what the runtime builds from the published connection and the
//! setup value. These cases pin its identity accessors, the type-erased state
//! lookup (including a value of another type), sharing across clones, and the
//! `Debug` output that must not leak state. End-to-end behaviour through a
//! server lives in `tests/connection_view`.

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
fn clones_of_a_view_lend_the_same_state() {
    let session = Session(2);
    let view = ConnectionView::detached().with_state(&session);
    let clone = view.clone();

    assert_eq!(
        view.state::<Session>(),
        clone.state::<Session>(),
        "a cloned view must lend the same value"
    );
}

#[test]
fn preamble_is_recovered_by_its_own_type() {
    let view = ConnectionView::detached().with_preamble(Session(4));

    assert_eq!(
        view.preamble::<Session>(),
        Some(&Session(4)),
        "the view must report the preamble it was given"
    );
    assert!(
        view.preamble::<u32>().is_none(),
        "a mismatched preamble type must not downcast"
    );
}

#[test]
fn detached_view_reports_no_preamble() {
    assert!(
        ConnectionView::detached().preamble::<Session>().is_none(),
        "a detached view carries no preamble"
    );
}

#[test]
fn clones_of_a_view_share_one_preamble() {
    let witness = std::sync::Arc::new(());
    let view = ConnectionView::detached().with_preamble(std::sync::Arc::clone(&witness));
    let clone = view.clone();

    assert_eq!(
        std::sync::Arc::strong_count(&witness),
        2,
        "cloning a view must share its preamble, not copy it"
    );
    drop((view, clone));
    assert_eq!(
        std::sync::Arc::strong_count(&witness),
        1,
        "the preamble must be released with the last view"
    );
}

#[test]
fn lending_state_keeps_the_preamble() {
    let session = Session(9);
    let view = ConnectionView::detached()
        .with_preamble(7_u16)
        .with_state(&session);

    assert_eq!(
        view.preamble::<u16>(),
        Some(&7),
        "lending state must not discard the preamble"
    );
}

#[test]
fn view_from_an_origin_reports_its_peer_and_preamble() {
    let peer = SocketAddr::from(([127, 0, 0, 1], 4000));
    let origin = crate::hooks::ConnectionOrigin {
        peer_addr: Some(peer),
        preamble: Some(crate::hooks::DecodedPreamble::new(3_u16)),
    };

    let view = ConnectionView::from_origin(&origin);

    assert_eq!(view.peer_addr(), Some(peer), "the origin's peer must carry");
    assert_eq!(
        view.preamble::<u16>(),
        Some(&3),
        "the origin's preamble must carry"
    );
    assert_eq!(view.connection_id(), None, "an origin names no connection");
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
