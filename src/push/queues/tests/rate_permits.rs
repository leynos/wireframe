//! Rate-budget behaviour shared by the awaited and non-blocking push paths.
//!
//! One limiter serves both paths, so these cases pin that neither can overdraw
//! it: a refusal for capacity must not spend a permit, a closed connection must
//! outrank an exhausted window, and a producer parked on a full queue must not
//! bank a permit and burst once the queue drains.

use std::time::Duration;

use tokio::time;

use super::super::PushQueues;
use crate::push::{PushError, PushPolicy, PushPriority};

/// `try_push` draws on the same rate budget as the awaited helpers.
///
/// The limiter allows one push per second. After an awaited push consumes that
/// permit, the non-blocking path must refuse rather than overdraw the budget,
/// and it must do so without waiting. Once the window refills, the same handle
/// clone accepts the frame.
#[tokio::test]
async fn try_push_shares_the_rate_limit_with_awaited_pushes() {
    time::pause();
    let (mut queues, handle) = PushQueues::<u8>::builder()
        .high_capacity(4)
        .low_capacity(4)
        .rate(Some(1))
        .build()
        .expect("queue builds");
    let clone = handle.clone();

    handle
        .push_high_priority(1)
        .await
        .expect("the first push consumes the only permit");
    assert_eq!(
        clone.try_push(2, PushPriority::High, PushPolicy::DropIfFull),
        Err(PushError::RateLimited),
        "a clone must see the permit the awaited path consumed"
    );

    time::advance(Duration::from_secs(1)).await;
    clone
        .try_push(3, PushPriority::High, PushPolicy::DropIfFull)
        .expect("a replenished permit admits the non-blocking push");

    let (_, first) = queues.recv().await.expect("the awaited push is queued");
    let (_, second) = queues.recv().await.expect("the admitted push is queued");
    assert_eq!(
        (first, second),
        (1, 3),
        "the refused frame must not be queued"
    );
}

/// An awaited push waits for a permit a non-blocking push already spent.
///
/// The reverse of the case above, across lanes and handles: the budget is
/// exhausted by `try_push`, then an awaited push on another handle and the
/// other lane must stay pending until the window refills. The same future is
/// polled across the wait, so a reservation dropped and retried on every wake
/// would show up as an extra permit being available. The waiting push keeps its
/// lane slot for the whole wait: the low lane holds one frame, so a competing
/// non-blocking push is refused for capacity while the first one waits.
#[tokio::test]
async fn an_awaited_push_waits_for_a_permit_a_try_push_spent() {
    time::pause();
    let (mut queues, handle) = PushQueues::<u8>::builder()
        .high_capacity(4)
        .low_capacity(1)
        .rate(Some(1))
        .build()
        .expect("queue builds");
    let non_blocking = handle.clone();
    let awaited = handle.clone();

    non_blocking
        .try_push(1, PushPriority::High, PushPolicy::ReturnErrorIfFull)
        .expect("the first push consumes the only permit");

    let push = awaited.push_low_priority(2);
    tokio::pin!(push);
    assert!(
        futures::poll!(push.as_mut()).is_pending(),
        "the awaited push must wait for the next window"
    );
    assert_eq!(
        handle.try_push(3, PushPriority::Low, PushPolicy::ReturnErrorIfFull),
        Err(PushError::QueueFull),
        "the waiting push must hold its lane slot until its permit arrives"
    );

    time::advance(Duration::from_secs(1)).await;
    push.await
        .expect("the refilled permit admits the awaited push");

    let (_, first) = queues
        .recv()
        .await
        .expect("the non-blocking push is queued");
    let (priority, second) = queues.recv().await.expect("the awaited push is queued");
    assert_eq!((first, second), (1, 2), "both frames are delivered once");
    assert_eq!(
        priority,
        PushPriority::Low,
        "the awaited push keeps its lane"
    );
}

/// A non-blocking push refused for capacity spends no rate budget.
///
/// Capacity is reserved before a permit is drawn, so the refused high-priority
/// push leaves the last permit untouched. The low-priority lane has room of its
/// own, so its push must still be admitted. Drawing the permit first would have
/// spent it on the refused frame and rejected the low-priority push as
/// `RateLimited` with nothing queued.
#[tokio::test]
async fn try_push_refused_for_capacity_does_not_spend_a_rate_permit() {
    time::pause();
    let (mut queues, handle) = PushQueues::<u8>::builder()
        .high_capacity(1)
        .low_capacity(1)
        .rate(Some(2))
        .build()
        .expect("queue builds");

    handle
        .push_high_priority(1)
        .await
        .expect("the first push spends one permit and fills the high lane");
    assert_eq!(
        handle.try_push(2, PushPriority::High, PushPolicy::ReturnErrorIfFull),
        Err(PushError::QueueFull),
        "a full high lane must refuse the frame without spending the last permit"
    );
    handle
        .try_push(3, PushPriority::Low, PushPolicy::ReturnErrorIfFull)
        .expect("the low lane has room and the refusal spent no permit");

    let delivered = [queues.recv().await, queues.recv().await];
    assert_eq!(
        delivered,
        [Some((PushPriority::High, 1)), Some((PushPriority::Low, 3)),],
        "only the admitted frames are queued, in delivery order"
    );
}

/// A closed connection outranks an exhausted rate limit on the non-blocking
/// path.
///
/// `RateLimited` invites the producer to retry after the next window, which is
/// advice that can never succeed once the receiver is gone. Reporting the
/// closure first ends the producer's work instead of postponing it by a refill
/// interval.
#[tokio::test]
async fn try_push_reports_a_closed_connection_before_an_exhausted_rate_limit() {
    time::pause();
    let (queues, handle) = PushQueues::<u8>::builder()
        .high_capacity(1)
        .low_capacity(1)
        .rate(Some(1))
        .build()
        .expect("queue builds");
    handle
        .push_high_priority(1)
        .await
        .expect("the first push consumes the only permit");
    drop(queues);

    assert_eq!(
        handle.try_push(2, PushPriority::High, PushPolicy::ReturnErrorIfFull),
        Err(PushError::Closed),
        "a closed connection is permanent, so it must outrank the rate limit"
    );
}

/// An awaited push reports the closure rather than waiting for a refill.
///
/// The permit loop sleeps between attempts, so a push that only learns about
/// the closure after acquiring a token would keep the producer parked for a
/// whole refill window — and would never succeed even then.
#[tokio::test]
async fn awaited_push_reports_closed_without_waiting_for_a_rate_token() {
    time::pause();
    let (queues, handle) = PushQueues::<u8>::builder()
        .high_capacity(1)
        .low_capacity(1)
        .rate(Some(1))
        .build()
        .expect("queue builds");
    handle
        .push_high_priority(1)
        .await
        .expect("the first push consumes the only permit");
    drop(queues);

    // Paused time auto-advances whenever the runtime goes idle, so a multi-
    // second budget would let the permit sleep elapse and hide the wait this
    // test is about. A zero budget admits only a future that is ready on its
    // first poll.
    let outcome = time::timeout(Duration::ZERO, handle.push_high_priority(2))
        .await
        .expect("a closed connection must be reported without waiting for a refill");
    assert_eq!(outcome, Err(PushError::Closed));
}

/// Producers parked on a full queue hold no rate permit while they wait.
///
/// Capacity is reserved before a permit is drawn. A producer that instead took
/// a permit first and then parked on a full queue would bank that permit, and
/// every banked frame would leave the queue together the instant the consumer
/// drained it — a burst that exceeds the configured rate.
///
/// The queue holds one frame and admits one per second, so the three parked
/// producers must leave one per second rather than all at once.
#[tokio::test]
async fn producers_parked_on_a_full_queue_do_not_burst_after_it_drains() {
    time::pause();
    let (mut queues, handle) = PushQueues::<u8>::builder()
        .high_capacity(1)
        .low_capacity(1)
        .rate(Some(1))
        .build()
        .expect("queue builds");
    handle
        .push_high_priority(1)
        .await
        .expect("the first push consumes the window's permit and fills the queue");

    let parked = tokio::spawn({
        let producer = handle.clone();
        async move {
            futures::join!(
                producer.push_high_priority(2),
                producer.push_high_priority(3),
                producer.push_high_priority(4),
            )
        }
    });
    // Let the parked producers observe the full queue before time moves on.
    tokio::task::yield_now().await;
    // Time passes with the queue still full, so a producer that banked a
    // permit would have one in hand by now.
    time::advance(Duration::from_secs(3)).await;

    assert_eq!(
        queues.recv().await,
        Some((PushPriority::High, 1)),
        "the queued frame is drained first"
    );
    assert_eq!(
        queues.recv().await,
        Some((PushPriority::High, 2)),
        "the permit accumulated while parked admits the next frame"
    );
    assert!(
        time::timeout(Duration::ZERO, queues.recv()).await.is_err(),
        "the third frame must wait for the next refill, not leave with the second"
    );
    time::advance(Duration::from_secs(1)).await;
    assert_eq!(queues.recv().await, Some((PushPriority::High, 3)));
    assert!(
        time::timeout(Duration::ZERO, queues.recv()).await.is_err(),
        "the fourth frame must also wait for a refill"
    );
    time::advance(Duration::from_secs(1)).await;
    assert_eq!(queues.recv().await, Some((PushPriority::High, 4)));

    assert_eq!(
        parked.await.expect("the producer task must not panic"),
        (Ok(()), Ok(()), Ok(())),
        "every parked frame is eventually admitted"
    );
}

/// Two back-to-back non-blocking pushes draw on one window.
///
/// The lane has room for all three frames, so a refusal can only come from the
/// limiter. The refused frame is not queued, and the next window admits the
/// third attempt.
#[tokio::test(start_paused = true)]
async fn back_to_back_try_pushes_share_one_window() {
    let (mut queues, handle) = PushQueues::<u8>::builder()
        .high_capacity(3)
        .low_capacity(3)
        .rate(Some(1))
        .build()
        .expect("queue builds");

    handle
        .try_push(1, PushPriority::High, PushPolicy::ReturnErrorIfFull)
        .expect("the first push takes the window's only permit");
    assert_eq!(
        handle.try_push(2, PushPriority::High, PushPolicy::ReturnErrorIfFull),
        Err(PushError::RateLimited),
        "the second immediate push has no permit to draw"
    );

    time::advance(Duration::from_secs(1)).await;
    handle
        .try_push(3, PushPriority::High, PushPolicy::ReturnErrorIfFull)
        .expect("the refilled window admits the third frame");

    assert_eq!(queues.recv().await, Some((PushPriority::High, 1)));
    assert_eq!(queues.recv().await, Some((PushPriority::High, 3)));
    assert!(
        time::timeout(Duration::ZERO, queues.recv()).await.is_err(),
        "the refused frame must not be queued"
    );
}

/// An awaited high-priority push waits for a permit a `try_push` spent.
///
/// The lane has room for both frames, so only the shared budget can hold the
/// awaited push back. It stays pending until the next refill, then completes.
#[tokio::test(start_paused = true)]
async fn an_awaited_high_priority_push_waits_for_a_permit_a_try_push_spent() {
    let (mut queues, handle) = PushQueues::<u8>::builder()
        .high_capacity(3)
        .low_capacity(3)
        .rate(Some(1))
        .build()
        .expect("queue builds");
    let awaited = handle.clone();

    handle
        .try_push(1, PushPriority::High, PushPolicy::ReturnErrorIfFull)
        .expect("the non-blocking push takes the window's only permit");

    let push = awaited.push_high_priority(2);
    tokio::pin!(push);
    assert!(
        futures::poll!(push.as_mut()).is_pending(),
        "the awaited push must wait for the next window"
    );

    time::advance(Duration::from_secs(1)).await;
    push.await
        .expect("the refilled permit admits the awaited push");

    assert_eq!(queues.recv().await, Some((PushPriority::High, 1)));
    assert_eq!(queues.recv().await, Some((PushPriority::High, 2)));
}
