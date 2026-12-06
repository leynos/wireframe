//! Deterministic coverage of the seal gate.
//!
//! The gate makes a producer's final enqueue and the drain's snapshot mutually
//! exclusive. These tests hold the gate directly, modelling the instant
//! between a producer's closure check and its send, establish that the other
//! side has started before asserting it is blocked, and cover both outcomes:
//! a frame accepted inside the gate reaches the drain, and a push attempted
//! after the seal is refused. A final case parks a producer on the rate
//! limiter while it holds a reserved queue slot, seals the lanes underneath it,
//! and checks that the wake observes the seal rather than sending.

use std::{sync::Arc, time::Duration};

use tokio_util::sync::CancellationToken;

use super::push_ordering::actor_with_lanes;
use crate::{
    app::Envelope,
    connection::{ConnectionActor, ConnectionChannels, UntrackedActorInit},
    hooks::{ConnectionContext, ProtocolHooks},
    push::{PushError, PushHandle, PushPolicy, PushPriority, PushQueues, queues::seal},
};

/// How long a blocked call is observed before the gate is released.
///
/// The producer signals that it is about to call, then this pause gives it time
/// to reach the gate, so a missing result means the gate blocked it rather than
/// that the thread never started.
const BLOCKED_OBSERVATION: Duration = Duration::from_millis(100);

/// A `try_push` that reserved before the seal is refused after it.
///
/// `try_push` reserves queue capacity and only then enters the seal gate. The
/// test holds the gate, so the producer necessarily parks between its
/// reservation and its send; sealing from inside that same critical section
/// forces the interleaving rather than racing for it. The woken producer must
/// observe the closed lane and drop its reservation instead of sending into a
/// lane nothing will read.
#[test]
fn a_try_push_reservation_is_refused_when_the_seal_wins() {
    let (mut actor, handle) = actor_with_lanes().expect("the queues build");
    let gate = Arc::clone(&actor.seal);
    let guard = seal::enter(&gate);
    let (tx, rx) = std::sync::mpsc::channel();
    let (started_tx, started_rx) = std::sync::mpsc::channel();

    std::thread::scope(|scope| {
        let producer = &handle;
        scope.spawn(move || {
            started_tx.send(()).ok();
            let pushed = producer.try_push(
                Envelope::new(0, None, vec![9]),
                PushPriority::High,
                PushPolicy::ReturnErrorIfFull,
            );
            tx.send(pushed).ok();
        });
        started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the producer starts");
        assert!(
            rx.recv_timeout(BLOCKED_OBSERVATION).is_err(),
            "the producer must wait for the seal gate"
        );

        // The producer has reserved capacity and is parked here, so this seal
        // happens between its reservation and its send.
        let drained = actor.seal_lanes();
        assert!(
            drained.frames.is_empty(),
            "no frame may be queued before the seal"
        );
        drop(guard);

        let pushed = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the producer resumes once the gate is free");
        assert_eq!(
            pushed,
            Err(PushError::Closed),
            "a reservation held across the seal must be refused"
        );
    });
}

/// The seal gate makes a producer's final enqueue and the drain's snapshot
/// mutually exclusive.
///
/// Holding the gate models the instant between a producer's closure check and
/// its send: the producer must wait, and the frame it then accepts must reach
/// the drain.
#[test]
fn a_producer_waits_for_the_seal_gate() {
    let (mut actor, handle) = actor_with_lanes().expect("the queues build");
    let gate = Arc::clone(&actor.seal);
    let guard = seal::enter(&gate);
    let frame = Envelope::new(0, None, vec![9]);
    let (tx, rx) = std::sync::mpsc::channel();
    let (started_tx, started_rx) = std::sync::mpsc::channel();

    std::thread::scope(|scope| {
        let producer = &handle;
        scope.spawn(move || {
            started_tx.send(()).ok();
            let pushed =
                producer.try_push(frame, PushPriority::High, PushPolicy::ReturnErrorIfFull);
            tx.send(pushed).ok();
        });
        started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the producer starts");
        assert!(
            rx.recv_timeout(BLOCKED_OBSERVATION).is_err(),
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

/// The awaited push shares the same gate as `try_push`.
///
/// It therefore also waits for the drain's seal to pass before it enqueues.
#[test]
fn an_awaited_push_waits_for_the_seal_gate() {
    let (mut actor, handle) = actor_with_lanes().expect("the queues build");
    let gate = Arc::clone(&actor.seal);
    let guard = seal::enter(&gate);
    let frame = Envelope::new(0, None, vec![9]);
    let (tx, rx) = std::sync::mpsc::channel();
    let (started_tx, started_rx) = std::sync::mpsc::channel();

    std::thread::scope(|scope| {
        let producer = &handle;
        scope.spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("the test runtime builds");
            started_tx.send(()).ok();
            let pushed = runtime.block_on(producer.push_high_priority(frame));
            tx.send(pushed).ok();
        });
        started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the producer starts");
        assert!(
            rx.recv_timeout(BLOCKED_OBSERVATION).is_err(),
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

/// The drain waits for a producer that is already inside the gate.
///
/// The frame queued before the gate is the accepted outcome this case keeps:
/// holding the gate models a producer whose reservation and send are in
/// progress, so the snapshot must wait and the frame must still be taken.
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
    let (started_tx, started_rx) = std::sync::mpsc::channel();

    std::thread::scope(|scope| {
        let drain_actor = &mut actor;
        scope.spawn(move || {
            started_tx.send(()).ok();
            let drained = drain_actor.take_pending_pushes().frames.len();
            tx.send(drained).ok();
        });
        started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the drain starts");
        assert!(
            rx.recv_timeout(BLOCKED_OBSERVATION).is_err(),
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

/// Lanes whose rate limiter admits one push per second.
///
/// The second push reserves queue capacity and then parks waiting for a rate
/// permit, which is the state a producer holds across a seal.
fn rate_limited_lanes()
-> Result<(ConnectionActor<Envelope, ()>, PushHandle<Envelope>), crate::push::PushConfigError> {
    let (queues, handle) = PushQueues::<Envelope>::builder()
        .high_capacity(4)
        .low_capacity(4)
        .rate(Some(1))
        .build()?;
    let actor = ConnectionActor::new_untracked(UntrackedActorInit {
        channels: ConnectionChannels::new(queues, handle.clone()),
        response: None,
        shutdown: CancellationToken::new(),
        hooks: ProtocolHooks::default(),
        ctx: ConnectionContext::default(),
    });
    Ok((actor, handle))
}

/// A producer holding a reservation across the seal is refused.
///
/// The producer reserves queue capacity, then parks waiting for a rate permit.
/// While it waits, the drain seals the lanes. The reservation it still holds
/// must not turn into a send into a lane nothing will read: waking must
/// observe the closed lane and report [`PushError::Closed`]. Time is paused so
/// the parked state and the wake are deterministic rather than timing-based.
#[tokio::test(start_paused = true)]
async fn a_reservation_held_across_the_seal_is_refused() {
    let (mut actor, handle) = rate_limited_lanes().expect("the queues build");
    handle
        .push_high_priority(Envelope::new(0, None, vec![1]))
        .await
        .expect("the first push takes the rate token");

    // This push reserves capacity, then parks for a refill while holding it.
    let push = handle.push_high_priority(Envelope::new(0, None, vec![2]));
    tokio::pin!(push);
    assert!(
        futures::poll!(push.as_mut()).is_pending(),
        "the producer must park holding its reservation"
    );

    // The drain seals while that reservation is held.
    let drained = actor.take_pending_pushes();
    assert_eq!(
        drained.frames.len(),
        1,
        "the frame accepted before the seal is drained"
    );

    // Waking after the permit poll interval must observe the sealed lane.
    tokio::time::advance(Duration::from_millis(20)).await;
    assert_eq!(
        futures::poll!(push.as_mut()),
        std::task::Poll::Ready(Err(PushError::Closed)),
        "a reservation held across the seal must be refused, not sent"
    );
}

/// A push attempted after the seal is refused on both paths.
///
/// The other outcome a racing producer can meet is refusal, so a frame is never
/// accepted into a lane the drain has already left.
#[test]
fn a_push_after_the_seal_is_refused_in_both_paths() {
    let (mut actor, handle) = actor_with_lanes().expect("the queues build");
    let _sealed = actor.take_pending_pushes();

    let refused = handle.try_push(
        Envelope::new(0, None, vec![1]),
        PushPriority::High,
        PushPolicy::ReturnErrorIfFull,
    );
    assert_eq!(
        refused,
        Err(PushError::Closed),
        "try_push is refused after the seal"
    );

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("the test runtime builds");
    let awaited = runtime.block_on(handle.push_high_priority(Envelope::new(0, None, vec![2])));
    assert_eq!(
        awaited,
        Err(PushError::Closed),
        "the awaited push is refused after the seal"
    );
}
