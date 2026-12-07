//! Queue polling and actor lifecycle-state tests.

use rstest::rstest;
use tokio::sync::mpsc;
use wireframe::connection::test_support::{ActorStateHarness, poll_queue_next};

#[tokio::test]
async fn poll_queue_reads_frame() {
    let (tx, mut rx) = mpsc::channel(1);
    tx.send(42).await.expect("send frame");

    let value = poll_queue_next(Some(&mut rx)).await;

    assert_eq!(value, Some(42), "value should equal Some(42)");
}

#[tokio::test]
async fn poll_queue_returns_none_for_absent_receiver() {
    let value = poll_queue_next(None).await;
    assert!(value.is_none(), "assertion failed: value.is_none()");
}

#[tokio::test]
async fn poll_queue_returns_none_after_close() {
    let (tx, mut rx) = mpsc::channel(1);
    drop(tx);

    let value = poll_queue_next(Some(&mut rx)).await;

    assert!(value.is_none(), "assertion failed: value.is_none()");
}

#[test]
fn actor_state_reports_shutting_down_after_start_shutdown() {
    // `is_shutting_down` is only ever asserted false elsewhere; drive the
    // transition and assert the positive polarity so a constant-`false`
    // mutant cannot survive.
    let mut harness = ActorStateHarness::new(false, false);
    assert!(!harness.snapshot().is_shutting_down, "should start active");

    harness.start_shutdown();
    let snapshot = harness.snapshot();
    assert!(snapshot.is_shutting_down, "should be shutting down");
    assert!(!snapshot.is_active, "shutting down is not active");
    assert!(!snapshot.is_done, "shutting down is not done");
}

// The response flag contributes only to the tracked-source count here: the
// harness never attaches a real stream, so the snapshot counters are read
// without any stream lifecycle.
#[rstest(
    has_response,
    has_multi,
    expected_total,
    case::baseline(false, false, 3),
    case::response_only(true, false, 4),
    case::multi_only(false, true, 4),
    case::response_and_multi(true, true, 5)
)]
fn actor_state_tracks_sources(has_response: bool, has_multi: bool, expected_total: usize) {
    let mut harness = ActorStateHarness::new(has_response, has_multi);
    let initial_snapshot = harness.snapshot();
    assert!(
        initial_snapshot.is_active
            && !initial_snapshot.is_shutting_down
            && !initial_snapshot.is_done,
        "assertion failed: snapshot.is_active && !snapshot.is_shutting_down && !snapshot.is_done"
    );
    assert_eq!(
        initial_snapshot.total_sources, expected_total,
        "the tracked total must count every configured source"
    );
    assert_eq!(
        initial_snapshot.closed_sources, 1,
        "the pre-closed shutdown source is the only initial closure"
    );

    for expected_closed in 2..expected_total {
        harness.mark_closed();
        let snapshot = harness.snapshot();
        assert_eq!(
            snapshot.total_sources, expected_total,
            "the tracked total must not change as sources close"
        );
        assert_eq!(
            snapshot.closed_sources, expected_closed,
            "each mark_closed must record exactly one closure"
        );
        assert!(
            snapshot.is_active && !snapshot.is_shutting_down && !snapshot.is_done,
            "assertion failed: snapshot.is_active && !snapshot.is_shutting_down && \
             !snapshot.is_done"
        );
    }

    harness.mark_closed();
    let final_snapshot = harness.snapshot();
    assert_eq!(
        final_snapshot.total_sources, expected_total,
        "the tracked total must not change as sources close"
    );
    assert_eq!(
        final_snapshot.closed_sources, final_snapshot.total_sources,
        "every tracked source must be closed once the actor finishes"
    );
    assert!(
        !final_snapshot.is_active && !final_snapshot.is_shutting_down && final_snapshot.is_done,
        "assertion failed: !final_snapshot.is_active && !final_snapshot.is_shutting_down && \
         final_snapshot.is_done"
    );
}
