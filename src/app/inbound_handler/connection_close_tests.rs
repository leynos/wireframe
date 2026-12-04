//! Unit coverage for preempting the connection loop on a close request.
//!
//! The end-to-end behaviour over a real transport is covered by
//! `tests/connection_close.rs`; these cases pin the race this module owns.

use std::{
    future::pending,
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use rstest::rstest;
use tokio::time::Instant;

use super::run_until_preempted;
use crate::close::{CloseControl, CloseMode, CloseRequest, ClosedGuard, DrainSignal};

/// Sets its flag when dropped, proving the loop future was released.
struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) { self.0.store(true, Ordering::Release); }
}

/// A loop that never returns and records when it is dropped.
async fn stalled_loop(dropped: Arc<AtomicBool>) -> io::Result<()> {
    let _flag = DropFlag(dropped);
    pending().await
}

/// Build a control with its connection task attached.
fn attached() -> (Arc<CloseControl>, ClosedGuard) {
    let control = Arc::new(CloseControl::new());
    let guard = ClosedGuard::attach(Arc::clone(&control));
    (control, guard)
}

#[rstest]
#[case::clean(true)]
#[case::failed(false)]
#[tokio::test]
async fn a_loop_that_returns_reports_its_own_result(#[case] is_clean: bool) {
    let (control, _guard) = attached();
    let run = async move {
        if is_clean {
            Ok(())
        } else {
            Err(io::Error::other("transport failed"))
        }
    };

    let outcome = run_until_preempted(run, &control, &DrainSignal::default()).await;

    assert_eq!(
        outcome.is_ok(),
        is_clean,
        "the loop's own result is returned unchanged"
    );
}

#[tokio::test]
async fn a_finished_loop_wins_over_a_pending_close() {
    let (control, _guard) = attached();
    assert_eq!(
        control.request(CloseMode::Immediate),
        Ok(CloseRequest::Accepted),
        "the immediate close is recorded before the loop is polled"
    );

    let outcome = run_until_preempted(
        async { Err(io::Error::other("transport failed")) },
        &control,
        &DrainSignal::default(),
    )
    .await;

    assert!(
        outcome.is_err(),
        "a result the loop already produced must not be replaced by the close"
    );
}

#[tokio::test]
async fn an_immediate_close_drops_a_stalled_loop() {
    let (control, _guard) = attached();
    let dropped = Arc::new(AtomicBool::new(false));
    assert_eq!(
        control.request(CloseMode::Immediate),
        Ok(CloseRequest::Accepted),
        "the immediate close is recorded"
    );

    let outcome = run_until_preempted(
        stalled_loop(Arc::clone(&dropped)),
        &control,
        &DrainSignal::default(),
    )
    .await;

    assert!(outcome.is_ok(), "a requested close is not an error");
    assert!(
        dropped.load(Ordering::Acquire),
        "the stalled loop must be dropped, cancelling its work"
    );
}

#[tokio::test(start_paused = true)]
async fn a_graceful_close_drops_a_stalled_loop_at_its_deadline() {
    const DEADLINE: Duration = Duration::from_secs(7);
    let (control, _guard) = attached();
    let dropped = Arc::new(AtomicBool::new(false));
    let started = Instant::now();
    assert_eq!(
        control.request(CloseMode::graceful(DEADLINE)),
        Ok(CloseRequest::Accepted),
        "the graceful close is recorded"
    );

    let outcome = run_until_preempted(
        stalled_loop(Arc::clone(&dropped)),
        &control,
        &DrainSignal::default(),
    )
    .await;

    assert!(outcome.is_ok(), "an expired graceful close is not an error");
    assert_eq!(
        started.elapsed(),
        DEADLINE,
        "the loop keeps the whole deadline before it is dropped"
    );
    assert!(
        dropped.load(Ordering::Acquire),
        "the stalled loop must be dropped once the deadline passes"
    );
}

#[tokio::test(start_paused = true)]
async fn a_server_drain_becomes_a_graceful_close_bounded_by_its_deadline() {
    const DEADLINE: Duration = Duration::from_secs(4);
    let (control, _guard) = attached();
    let drain = DrainSignal::default();
    let dropped = Arc::new(AtomicBool::new(false));
    let started = Instant::now();
    drain.request(DEADLINE);

    let outcome = run_until_preempted(stalled_loop(Arc::clone(&dropped)), &control, &drain).await;

    assert!(outcome.is_ok(), "a server drain is not an error");
    assert_eq!(
        control.drain_deadline(),
        Some(started + DEADLINE),
        "the drain is forwarded to the connection as a graceful close"
    );
    assert_eq!(
        started.elapsed(),
        DEADLINE,
        "the server's deadline bounds a connection that cannot finish"
    );
    assert!(
        dropped.load(Ordering::Acquire),
        "the stalled loop must be dropped once the server's deadline passes"
    );
}

#[tokio::test(start_paused = true)]
async fn a_server_drain_bounds_a_connection_already_draining_for_longer() {
    const OWN_DEADLINE: Duration = Duration::from_secs(600);
    const SERVER_DEADLINE: Duration = Duration::from_secs(2);
    let (control, _guard) = attached();
    let drain = DrainSignal::default();
    let started = Instant::now();
    assert_eq!(
        control.request(CloseMode::graceful(OWN_DEADLINE)),
        Ok(CloseRequest::Accepted),
        "the connection starts its own, longer close"
    );
    drain.request(SERVER_DEADLINE);

    let outcome = run_until_preempted(
        stalled_loop(Arc::new(AtomicBool::new(false))),
        &control,
        &drain,
    )
    .await;

    assert!(outcome.is_ok(), "a server drain is not an error");
    assert_eq!(
        started.elapsed(),
        SERVER_DEADLINE,
        "the server's deadline applies even though the connection kept its own"
    );
}
