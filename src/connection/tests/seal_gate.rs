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

/// Which push path a gate case drives.
#[derive(Clone, Copy)]
enum PushPath {
    /// The non-blocking `try_push`.
    Try,
    /// The awaited `push_high_priority`.
    Awaited,
}

/// Hold the gate, run `push` on another thread, and release after `while_held`.
///
/// The producer signals that it is about to call, then the caller observes a
/// whole `BLOCKED_OBSERVATION` without a result before `while_held` runs. That
/// proves the push is parked at the gate before the critical section continues,
/// so a seal performed inside `while_held` really does precede the send.
///
/// Returns the push's own result, or a message naming the synchronization step
/// that failed.
fn push_under_held_gate<F, W>(
    gate: &seal::SealGate,
    push: F,
    while_held: W,
) -> Result<Result<(), PushError>, &'static str>
where
    F: FnOnce() -> Result<(), PushError> + Send,
    W: FnOnce(),
{
    let guard = seal::enter(gate);
    let (tx, rx) = std::sync::mpsc::channel();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    std::thread::scope(move |scope| {
        scope.spawn(move || {
            started_tx.send(()).ok();
            let pushed = push();
            tx.send(pushed).ok();
        });
        started_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| "the producer starts")?;
        if rx.recv_timeout(BLOCKED_OBSERVATION).is_ok() {
            return Err("the push waits for the seal gate");
        }
        while_held();
        drop(guard);
        rx.recv_timeout(Duration::from_secs(5))
            .map_err(|_| "the push resumes once the gate is free")
    })
}

/// A `try_push` that reserved before the seal is refused after it.
///
/// The test hook parks the producer immediately after `try_reserve` and before
/// the gate, so the reservation provably exists when the lanes are sealed. The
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

        proceed_tx.send(()).ok();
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
/// forced to wait there. Once released, the producer's frame must be in the
/// snapshot the waiting drain takes, proving the accepted outcome rather than
/// racing for it.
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
    std::thread::scope(|scope| {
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

        let drain_actor = &mut actor;
        scope.spawn(move || {
            drain_tx
                .send(drain_actor.take_pending_pushes().frames.len())
                .ok();
        });
        assert!(
            drain_rx.recv_timeout(BLOCKED_OBSERVATION).is_err(),
            "the drain must wait for the producer's gate"
        );

        proceed_tx.send(()).ok();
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

/// Both push paths wait for the seal gate before enqueueing.
///
/// Holding the gate models the instant between a producer's closure check and
/// its send: the producer must wait, and the frame it then accepts must reach
/// the drain.
#[rstest::rstest]
#[case::try_push(PushPath::Try)]
#[case::awaited(PushPath::Awaited)]
#[test]
fn a_push_waits_for_the_seal_gate(#[case] path: PushPath) {
    let (mut actor, handle) = actor_with_lanes().expect("the queues build");
    let gate = Arc::clone(&actor.seal);
    let pushed = push_under_held_gate(
        &gate,
        move || match path {
            PushPath::Try => handle.try_push(
                Envelope::new(0, None, vec![9]),
                PushPriority::High,
                PushPolicy::ReturnErrorIfFull,
            ),
            PushPath::Awaited => {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("the test runtime builds");
                runtime.block_on(handle.push_high_priority(Envelope::new(0, None, vec![9])))
            }
        },
        || {},
    );

    let push_result = match pushed {
        Ok(push_result) => push_result,
        Err(why) => panic!("the gate sequence is not synchronized: {why}"),
    };
    assert_eq!(push_result, Ok(()), "the lane had room for the frame");
    assert_eq!(
        actor.take_pending_pushes().frames.len(),
        1,
        "a frame accepted inside the gate reaches the drain"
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
