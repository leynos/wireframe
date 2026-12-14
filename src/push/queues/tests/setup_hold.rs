//! The setup hold turns an unbounded wait for capacity into a prompt refusal.
//!
//! A server holds a connection's queues while its setup callback runs, because
//! nothing drains them until the callback returns. These cases pin what an
//! awaited push does in that window and that the hold changes nothing outside
//! it: below capacity a frame is accepted, a full lane is refused at once and
//! the refused frame goes nowhere, and once the hold is released a full lane is
//! ordinary back-pressure again. The non-blocking `try_push` shares that
//! contract while the hold is set, whatever its policy, so a caller never sees
//! `Ok` for a frame that was dropped with nothing to drain it; after release
//! its drop policies apply as usual.

use futures::FutureExt;
#[cfg(feature = "metrics")]
use metrics_util::debugging::{DebugValue, DebuggingRecorder};
use rstest::rstest;

use super::super::{PushHandle, PushQueues};
#[cfg(feature = "metrics")]
use crate::metrics::PUSH_REFUSALS;
use crate::push::{PushError, PushPolicy, PushPriority};

/// Build single-slot queues whose handle is held as a server holds it.
fn held_queues() -> (PushQueues<u8>, PushHandle<u8>) {
    let (queues, handle) = PushQueues::<u8>::builder()
        .high_capacity(1)
        .low_capacity(1)
        .unlimited()
        .build()
        .expect("queue builds");
    handle.hold_for_setup();
    (queues, handle)
}

/// Push `frame` on `priority` through the awaited helper for that lane.
async fn push(handle: &PushHandle<u8>, priority: PushPriority, frame: u8) -> Result<(), PushError> {
    match priority {
        PushPriority::High => handle.push_high_priority(frame).await,
        PushPriority::Low => handle.push_low_priority(frame).await,
    }
}

/// Below capacity, a held lane accepts an awaited push without waiting.
#[rstest]
#[case::high(PushPriority::High)]
#[case::low(PushPriority::Low)]
#[tokio::test]
async fn held_lane_accepts_a_push_below_capacity(#[case] priority: PushPriority) {
    let (mut queues, handle) = held_queues();

    let accepted = push(&handle, priority, 1).now_or_never();

    assert_eq!(
        accepted,
        Some(Ok(())),
        "a held lane with room must accept the push at once"
    );
    assert_eq!(
        queues.recv().await,
        Some((priority, 1)),
        "the accepted frame must be queued for the connection"
    );
}

/// A full, held lane refuses an awaited push instead of waiting.
#[rstest]
#[case::high(PushPriority::High)]
#[case::low(PushPriority::Low)]
#[tokio::test]
async fn held_lane_refuses_a_push_at_capacity_without_waiting(#[case] priority: PushPriority) {
    #[cfg(feature = "metrics")]
    let recorder = DebuggingRecorder::new();
    #[cfg(feature = "metrics")]
    let snapshotter = recorder.snapshotter();
    // The recorder is thread-local, and a current-thread runtime keeps the
    // push on this test's thread.
    #[cfg(feature = "metrics")]
    let _recorder = ::metrics::set_default_local_recorder(&recorder);
    let (mut queues, handle) = held_queues();
    push(&handle, priority, 1)
        .await
        .expect("the first push fills the lane");

    let refused = push(&handle, priority, 2).now_or_never();

    assert_eq!(
        refused,
        Some(Err(PushError::QueueFull)),
        "a full, held lane must refuse at once: nothing can free a slot"
    );
    assert_eq!(
        handle.wait_counters().awaited_capacity_waits,
        0,
        "a refused push must not be counted as having waited"
    );
    assert_eq!(
        queues.recv().await,
        Some((priority, 1)),
        "the accepted frame must still be delivered"
    );
    assert!(
        queues.recv().now_or_never().is_none(),
        "the refused frame must not have been queued"
    );
    #[cfg(feature = "metrics")]
    {
        let rows = snapshotter.snapshot().into_vec();
        let counted = rows.iter().find_map(|(key, _, _, value)| {
            let labelled = key
                .key()
                .labels()
                .any(|label| label.key() == "reason" && label.value() == "setup");
            match value {
                DebugValue::Counter(total) if labelled && key.key().name() == PUSH_REFUSALS => {
                    Some(*total)
                }
                _ => None,
            }
        });
        assert_eq!(
            counted,
            Some(1),
            "a setup-time refusal must be counted once under reason=setup"
        );
    }
}

/// A full, held lane refuses `try_push` under every policy.
///
/// A drop policy exists to relieve a running drain. With nothing draining,
/// reporting `Ok(())` after dropping or dead-lettering the frame would hide
/// the refusal from the caller, so a held full lane reports `QueueFull` under
/// `DropIfFull` and `WarnAndDropIfFull` too, and the frame goes nowhere.
#[rstest]
#[case::drop(PushPolicy::DropIfFull)]
#[case::warn_and_drop(PushPolicy::WarnAndDropIfFull)]
#[case::return_error(PushPolicy::ReturnErrorIfFull)]
#[tokio::test]
async fn held_full_lane_try_push_reports_the_refusal_under_every_policy(
    #[case] policy: PushPolicy,
) {
    let (dlq_tx, mut dlq_rx) = tokio::sync::mpsc::channel(1);
    let (mut queues, handle) = PushQueues::<u8>::builder()
        .high_capacity(1)
        .low_capacity(1)
        .unlimited()
        .dlq(Some(dlq_tx))
        .build()
        .expect("queue builds");
    handle.hold_for_setup();
    handle
        .push_high_priority(1)
        .await
        .expect("the first push fills the lane");

    let refused = handle.try_push(2, PushPriority::High, policy);

    assert_eq!(
        refused,
        Err(PushError::QueueFull),
        "a full, held lane must refuse instead of reporting a drop as acceptance"
    );
    assert!(
        dlq_rx.try_recv().is_err(),
        "the refused frame must not reach the dead-letter queue"
    );
    assert_eq!(
        queues.recv().await,
        Some((PushPriority::High, 1)),
        "only the accepted frame is queued for the connection"
    );
}

/// Once the hold is released, a full lane drops under a policy and reports `Ok`.
///
/// Setup is over, so a drain is running and the drop policy has its usual
/// meaning: the frame is dead-lettered and `try_push` reports acceptance.
#[rstest]
#[case::drop(PushPolicy::DropIfFull)]
#[case::warn_and_drop(PushPolicy::WarnAndDropIfFull)]
#[tokio::test]
async fn released_full_lane_try_push_applies_the_drop_policy(#[case] policy: PushPolicy) {
    let (dlq_tx, mut dlq_rx) = tokio::sync::mpsc::channel(1);
    let (mut queues, handle) = PushQueues::<u8>::builder()
        .high_capacity(1)
        .low_capacity(1)
        .unlimited()
        .dlq(Some(dlq_tx))
        .build()
        .expect("queue builds");
    handle.hold_for_setup();
    handle
        .push_high_priority(1)
        .await
        .expect("the first push fills the lane");
    handle.release_after_setup();

    let accepted = handle.try_push(2, PushPriority::High, policy);

    assert_eq!(
        accepted,
        Ok(()),
        "after setup the drop policy reports acceptance, as before"
    );
    assert_eq!(
        dlq_rx.recv().await,
        Some(2),
        "the dropped frame reaches the dead-letter queue"
    );
    assert_eq!(
        queues.recv().await,
        Some((PushPriority::High, 1)),
        "only the accepted frame is queued for the connection"
    );
}

/// The hold on one lane does not refuse a push the other lane has room for.
#[tokio::test]
async fn full_lane_does_not_refuse_a_push_on_the_other_lane() {
    let (_queues, handle) = held_queues();
    handle
        .push_high_priority(1)
        .await
        .expect("the high lane has room");

    let accepted = handle.push_low_priority(2).now_or_never();

    assert_eq!(
        accepted,
        Some(Ok(())),
        "capacity is per lane, so the low lane must still accept"
    );
}

/// Once released, a full lane is back-pressure again: the push waits.
#[tokio::test]
async fn released_lane_waits_for_capacity_again() {
    let (mut queues, handle) = held_queues();
    handle
        .push_high_priority(1)
        .await
        .expect("the first push fills the lane");
    handle.release_after_setup();

    let mut waiting = std::pin::pin!(handle.push_high_priority(2));
    assert!(
        waiting.as_mut().now_or_never().is_none(),
        "a released lane must wait for capacity, not refuse"
    );
    assert_eq!(
        queues.recv().await,
        Some((PushPriority::High, 1)),
        "draining the lane frees the slot"
    );
    waiting
        .await
        .expect("the waiting push completes once a slot is free");
    assert_eq!(
        queues.recv().await,
        Some((PushPriority::High, 2)),
        "the push that waited must be delivered"
    );
}

/// Queues built outside a server are never held.
#[tokio::test]
async fn queues_are_not_held_unless_a_server_holds_them() {
    let (_queues, handle) = PushQueues::<u8>::builder()
        .high_capacity(1)
        .low_capacity(1)
        .unlimited()
        .build()
        .expect("queue builds");
    handle
        .push_high_priority(1)
        .await
        .expect("the first push fills the lane");

    let waiting = handle.push_high_priority(2).now_or_never();

    assert!(
        waiting.is_none(),
        "a standalone queue must keep waiting for capacity"
    );
}
