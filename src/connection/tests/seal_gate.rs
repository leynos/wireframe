//! Deterministic coverage of the seal gate.
//!
//! The gate makes a producer's final enqueue and the drain's snapshot mutually
//! exclusive. These tests hold the gate directly, modelling the instant
//! between a producer's closure check and its send, and show that both push
//! paths and the drain wait for it rather than crossing it.

use std::{sync::Arc, time::Duration};

use super::push_ordering::actor_with_lanes;
use crate::{
    app::Envelope,
    push::{PushPolicy, PushPriority, queues::seal},
};

// The seal gate makes a producer's final enqueue and the drain's snapshot
// mutually exclusive. Holding the gate models the instant between a producer's
// closure check and its send: the producer must wait, and the frame it then
// accepts must reach the drain.
#[test]
fn a_producer_waits_for_the_seal_gate() {
    let (mut actor, handle) = actor_with_lanes().expect("the queues build");
    let gate = Arc::clone(&actor.seal);
    let guard = seal::enter(&gate);
    let frame = Envelope::new(0, None, vec![9]);
    let (tx, rx) = std::sync::mpsc::channel();

    std::thread::scope(|scope| {
        let producer = &handle;
        scope.spawn(move || {
            let pushed =
                producer.try_push(frame, PushPriority::High, PushPolicy::ReturnErrorIfFull);
            tx.send(pushed).ok();
        });
        assert!(
            rx.recv_timeout(Duration::from_millis(100)).is_err(),
            "the producer must wait for the seal gate"
        );
        drop(guard);
        let pushed = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the producer resumes once the gate is free");
        assert_eq!(pushed, Ok(()), "the lane had room for the frame");
    });

    let drained = actor.take_pending_pushes();
    assert_eq!(
        drained.frames.len(),
        1,
        "a frame accepted inside the gate reaches the drain"
    );
}

// The awaited push shares the same gate as `try_push`, so it also waits for
// the drain's seal to pass before it enqueues.
#[test]
fn an_awaited_push_waits_for_the_seal_gate() {
    let (mut actor, handle) = actor_with_lanes().expect("the queues build");
    let gate = Arc::clone(&actor.seal);
    let guard = seal::enter(&gate);
    let frame = Envelope::new(0, None, vec![9]);
    let (tx, rx) = std::sync::mpsc::channel();

    std::thread::scope(|scope| {
        let producer = &handle;
        scope.spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("the test runtime builds");
            let pushed = runtime.block_on(producer.push_high_priority(frame));
            tx.send(pushed).ok();
        });
        assert!(
            rx.recv_timeout(Duration::from_millis(100)).is_err(),
            "the awaited push must wait for the seal gate"
        );
        drop(guard);
        let pushed = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the awaited push resumes once the gate is free");
        assert_eq!(pushed, Ok(()), "the lane had room for the frame");
    });

    let drained = actor.take_pending_pushes();
    assert_eq!(
        drained.frames.len(),
        1,
        "the awaited push reaches the drain"
    );
}

// The drain waits for a producer that is already inside the gate, so a frame
// accepted there cannot slip past the snapshot. Holding the gate models a
// producer that has reserved capacity and is about to send.
#[test]
fn the_drain_waits_for_a_producer_inside_the_gate() {
    let (mut actor, handle) = actor_with_lanes().expect("the queues build");
    let frame = Envelope::new(0, None, vec![9]);
    handle
        .try_push(frame, PushPriority::High, PushPolicy::ReturnErrorIfFull)
        .expect("the lane has room");
    let gate = Arc::clone(&actor.seal);
    let guard = seal::enter(&gate);
    let (tx, rx) = std::sync::mpsc::channel();

    std::thread::scope(|scope| {
        let drain_actor = &mut actor;
        scope.spawn(move || {
            let drained = drain_actor.take_pending_pushes().frames.len();
            tx.send(drained).ok();
        });
        assert!(
            rx.recv_timeout(Duration::from_millis(100)).is_err(),
            "the drain must wait for a producer inside the seal gate"
        );
        drop(guard);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5))
                .expect("the drain resumes once the gate is free"),
            1,
            "the queued frame is drained"
        );
    });
}
