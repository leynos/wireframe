//! Independence of dead-letter drop accounting from the rate limiter.
//!
//! A frame refused for capacity is dead-lettered without spending a rate
//! permit, and a frame refused for rate is never counted as a DLQ loss. This
//! suite drives both refusals through the public push API and checks the
//! warning and the exported metric together, so a governor change cannot
//! quietly take ownership of the count.

use std::time::Duration;

use metrics_util::debugging::{DebugValue, DebuggingRecorder};
use rstest::rstest;
use tokio::{sync::mpsc, time};
use wireframe_testing::{LoggerHandle, logger};

use super::super::PushQueues;
use crate::{
    metrics::PUSH_DROPS,
    push::{PushError, PushPolicy, PushPriority},
    testkit::TestResult,
};

/// Frame type unique to this suite, so its warnings are the only ones parsed.
#[derive(Debug)]
struct RateAccountingFrame;

/// Extract the `dropped=` counts from this suite's DLQ warnings, in order.
///
/// Other library tests emit the same warning without taking the logger handle,
/// so only records naming [`RateAccountingFrame`] count as this test's.
fn reported_drop_counts(logger: &mut LoggerHandle) -> Vec<usize> {
    std::iter::from_fn(|| logger.pop())
        .filter(|record| {
            record.level() == log::Level::Warn
                && record.args().contains("DLQ dropped frames")
                && record.args().contains("RateAccountingFrame")
        })
        .filter_map(|record| {
            record
                .args()
                .split("dropped=")
                .nth(1)
                .and_then(|rest| rest.split(',').next())
                .and_then(|count| count.trim().parse::<usize>().ok())
        })
        .collect()
}

/// Total dead-letter losses recorded by a debugging metrics recorder.
fn recorded_drop_total(snapshotter: &metrics_util::debugging::Snapshotter) -> u64 {
    let samples = snapshotter.snapshot().into_vec();
    samples
        .iter()
        .filter_map(|(key, _, _, value)| (key.key().name() == PUSH_DROPS).then_some(value))
        .map(|value| match value {
            DebugValue::Counter(count) => *count,
            _ => 0,
        })
        .sum()
}

/// A rate refusal is not a dead-letter loss, and a capacity refusal spends no
/// rate budget.
///
/// The first awaited push fills the one-slot high lane and spends the only
/// permit. The next high-lane drop is refused by the full lane and the closed
/// DLQ, counting once toward the cadence. A low-lane push then has free
/// capacity but no permit, so it must report `RateLimited` without touching the
/// DLQ count or the drop metric. The final high-lane drop completes a cadence
/// of two, so one warning reports exactly those two losses.
#[rstest]
#[tokio::test]
async fn rate_refusals_do_not_change_dead_letter_accounting(
    mut logger: LoggerHandle,
) -> TestResult {
    time::pause();
    let (dlq_tx, dlq_rx) = mpsc::channel(1);
    drop(dlq_rx);
    let (_queues, handle) = PushQueues::<RateAccountingFrame>::builder()
        .high_capacity(1)
        .low_capacity(4)
        .rate(Some(1))
        .dlq(Some(dlq_tx))
        .dlq_log_every_n(2)
        .dlq_log_interval(Duration::from_secs(3600))
        .build()
        .expect("queue builds");

    handle
        .push_high_priority(RateAccountingFrame)
        .await
        .expect("the first push fills the high lane and spends the only permit");
    logger.clear();

    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    ::metrics::with_local_recorder(&recorder, || {
        handle
            .try_push(
                RateAccountingFrame,
                PushPriority::High,
                PushPolicy::DropIfFull,
            )
            .expect("a drop is not an error under DropIfFull");
        assert_eq!(
            handle.try_push(
                RateAccountingFrame,
                PushPriority::Low,
                PushPolicy::ReturnErrorIfFull,
            ),
            Err(PushError::RateLimited),
            "the low lane has room, so only the exhausted permit can refuse it"
        );
        handle
            .try_push(
                RateAccountingFrame,
                PushPriority::High,
                PushPolicy::DropIfFull,
            )
            .expect("a drop is not an error under DropIfFull");
    });

    assert_eq!(
        reported_drop_counts(&mut logger),
        [2],
        "one warning must report exactly the two DLQ losses"
    );
    assert_eq!(
        recorded_drop_total(&snapshotter),
        2,
        "the rate-limited push must not be counted as a DLQ loss"
    );
    Ok(())
}
