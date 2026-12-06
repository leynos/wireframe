//! Forced reservation-versus-seal interleavings.
//!
//! These tests install a test-only hook inside `try_push` so the producer can
//! be parked at a real boundary: immediately after `try_reserve` and before the
//! gate, or once it holds the gate. The drain is then started while the
//! producer is known to be at that point, which forces the interleaving instead
//! of racing for it. Both outcomes are covered: a reservation held across the
//! seal is refused, and a producer accepted inside the gate precedes the
//! drain's snapshot.

use std::{sync::Arc, time::Duration};

use super::{push_ordering::actor_with_lanes, seal_gate::BLOCKED_OBSERVATION};
use crate::{
    app::Envelope,
    push::{PushError, PushPolicy, PushPriority, queues::seal},
};

/// Releases a blocked producer when dropped.
///
/// A failing assertion must not leave a scoped thread waiting for a signal the
/// test never sends, so the guard releases the producer on both the success
/// and the failure path.
struct ReleaseOnDrop(Option<std::sync::mpsc::Sender<()>>);

impl ReleaseOnDrop {
    /// Send the release signal, if it has not been sent yet.
    fn release(&mut self) {
        if let Some(tx) = self.0.take() {
            tx.send(()).ok();
        }
    }
}

impl Drop for ReleaseOnDrop {
    fn drop(&mut self) { self.release(); }
}

/// Wait until `condition` holds, failing the test if it does not in time.
fn wait_until(limit: Duration, mut condition: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + limit;
    while !condition() {
        assert!(
            std::time::Instant::now() < deadline,
            "the condition was not reached in time"
        );
        std::thread::yield_now();
    }
}

/// A `try_push` that reserved before the seal is refused after it.
///
/// The hook parks the producer immediately after `try_reserve` and before the
/// gate, so the reservation provably exists when the lanes are sealed. The
/// woken producer must observe the closed lane and drop its reservation instead
/// of sending into a lane nothing will read.
#[test]
fn a_try_push_reservation_is_refused_when_the_seal_wins() {
    let (mut actor, handle) = actor_with_lanes().expect("the queues build");
    let (reserved_tx, reserved_rx) = std::sync::mpsc::channel();
    let (proceed_tx, proceed_rx) = std::sync::mpsc::channel();
    let proceed = std::sync::Mutex::new(proceed_rx);
    handle.set_test_hook(Some(Arc::new(move |point: &'static str| {
        if point == "try_reserved" {
            reserved_tx.send(()).ok();
            proceed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .recv()
                .unwrap_or(());
        }
    })));

    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let mut release = ReleaseOnDrop(Some(proceed_tx));
        let producer = &handle;
        scope.spawn(move || {
            let pushed = producer.try_push(
                Envelope::new(0, None, vec![9]),
                PushPriority::High,
                PushPolicy::ReturnErrorIfFull,
            );
            tx.send(pushed).ok();
        });
        reserved_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the producer reserves before the gate");

        // The producer is parked after `try_reserve`, so sealing now happens
        // between its reservation and its send.
        let gate = Arc::clone(&actor.seal);
        let guard = seal::enter(&gate);
        let drained = actor.seal_lanes();
        assert!(
            drained.frames.is_empty(),
            "no frame may be queued before the seal"
        );
        drop(guard);

        release.release();
        let pushed = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the producer resumes");
        assert_eq!(
            pushed,
            Err(PushError::Closed),
            "a reservation held across the seal must be refused"
        );
    });
}

/// A producer accepted inside the gate precedes the drain's snapshot.
///
/// The hook parks the producer after it has acquired the gate, so the drain is
/// forced to reach the gate and wait there. Once released, the producer's frame
/// must be in the snapshot the waiting drain takes.
#[test]
fn an_accepted_producer_precedes_the_drain_snapshot() {
    let (mut actor, handle) = actor_with_lanes().expect("the queues build");
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (proceed_tx, proceed_rx) = std::sync::mpsc::channel();
    let proceed = std::sync::Mutex::new(proceed_rx);
    handle.set_test_hook(Some(Arc::new(move |point: &'static str| {
        if point == "try_in_gate" {
            entered_tx.send(()).ok();
            proceed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .recv()
                .unwrap_or(());
        }
    })));

    let (push_tx, push_rx) = std::sync::mpsc::channel();
    let (drain_tx, drain_rx) = std::sync::mpsc::channel();
    let gate = Arc::clone(&actor.seal);
    std::thread::scope(|scope| {
        let mut release = ReleaseOnDrop(Some(proceed_tx));
        let producer = &handle;
        scope.spawn(move || {
            let pushed = producer.try_push(
                Envelope::new(0, None, vec![9]),
                PushPriority::High,
                PushPolicy::ReturnErrorIfFull,
            );
            push_tx.send(pushed).ok();
        });
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the producer holds the gate");
        let attempts_before = seal::attempts(&gate);

        let drain_actor = &mut actor;
        scope.spawn(move || {
            drain_tx
                .send(drain_actor.take_pending_pushes().frames.len())
                .ok();
        });
        // The drain must reach the gate while the producer still holds it.
        wait_until(Duration::from_secs(5), || {
            seal::attempts(&gate) > attempts_before
        });
        assert!(
            drain_rx.recv_timeout(BLOCKED_OBSERVATION).is_err(),
            "the drain must wait for the producer's gate"
        );

        release.release();
        assert_eq!(
            push_rx.recv_timeout(Duration::from_secs(5)),
            Ok(Ok(())),
            "the producer's frame is accepted"
        );
        assert_eq!(
            drain_rx.recv_timeout(Duration::from_secs(5)),
            Ok(1),
            "the accepted frame is in the drain's snapshot"
        );
    });
}
