//! Loom models of the push handle's dead-letter accounting.
//!
//! Producers share one `PushHandle` with the connection actor that drains it.
//! Of everything on that shared path, two things are Loom primitives: the
//! `drops` counter and the `last_log` mutex on `DeadLetterState`, both touched
//! by `DeadLetterState::route_or_count` when a dropped frame cannot be sent to
//! the dead-letter queue. Those are what these models schedule.
//!
//! The queues themselves are Tokio channels, which Loom does not instrument.
//! The models use them only to put the handle into the state under test, a
//! full queue and a full dead-letter queue, and assert nothing about them: a
//! channel assertion here would pass or fail regardless of any interleaving
//! Loom chose.
#![cfg(loom)]
#![forbid(unsafe_code)]

use std::time::Duration;

use loom::{model, thread};
use rstest::rstest;
use tokio::sync::mpsc;
use wireframe::push::{PushHandle, PushPolicy, PushPriority, PushQueues};

/// Long enough that the interval branch of the drop logging never fires
/// within a model, so the count threshold is the only reset under test.
const NO_INTERVAL_RESET: Duration = Duration::from_secs(3600);

/// Queues, handle and dead-letter receiver, kept alive together.
struct Fixture {
    _queues: PushQueues<u8>,
    handle: PushHandle<u8>,
    _dlq_rx: Option<mpsc::Receiver<u8>>,
}

/// Build a handle whose `priority` queue is full.
///
/// With `dlq_capacity` of `Some(n)` the dead-letter queue exists with room
/// for `n` frames; with `None` there is no dead-letter queue at all.
fn full_queue(priority: PushPriority, dlq_capacity: Option<usize>, log_every_n: usize) -> Fixture {
    let (dlq_tx, dlq_rx) = match dlq_capacity {
        Some(capacity) => {
            let (tx, rx) = mpsc::channel(capacity);
            (Some(tx), Some(rx))
        }
        None => (None, None),
    };
    let (queues, handle) = PushQueues::<u8>::builder()
        .high_capacity(1)
        .low_capacity(1)
        .dlq(dlq_tx)
        .dlq_log_every_n(log_every_n)
        .dlq_log_interval(NO_INTERVAL_RESET)
        .unlimited()
        .build()
        .expect("queue configuration should be valid");
    handle
        .try_push(0, priority, PushPolicy::ReturnErrorIfFull)
        .expect("the first push fills the empty queue");
    Fixture {
        _queues: queues,
        handle,
        _dlq_rx: dlq_rx,
    }
}

/// Build a handle whose `priority` queue and one-frame dead-letter queue are
/// both full, so every further drop takes
/// `DeadLetterState::route_or_count`'s error branch.
fn full_queue_and_dlq(priority: PushPriority, log_every_n: usize) -> Fixture {
    let fixture = full_queue(priority, Some(1), log_every_n);
    fixture
        .handle
        .try_push(9, priority, PushPolicy::DropIfFull)
        .expect("a drop into a dead-letter queue with room succeeds");
    fixture
}

/// Drop one frame from each of two Loom threads and wait for both.
fn drop_concurrently(handle: &PushHandle<u8>, priority: PushPriority) {
    drop_from_each(handle, priority, &[1, 2]);
}

/// Drop one frame from each of `frames.len()` Loom threads and wait for all.
fn drop_from_each(handle: &PushHandle<u8>, priority: PushPriority, frames: &[u8]) {
    let producers: Vec<_> = frames
        .iter()
        .copied()
        .map(|frame| {
            let producer = handle.clone();
            thread::spawn(move || {
                producer
                    .try_push(frame, priority, PushPolicy::DropIfFull)
                    .expect("a drop is not an error under DropIfFull");
            })
        })
        .collect();
    for producer in producers {
        producer.join().expect("producer thread panicked");
    }
}

/// Drops each seeded model records through the production refusal path.
const SEEDED_REFUSALS: usize = 2;

/// Sum the counts the diagnostic reported, in `u128` so saturation cannot wrap.
fn reported_total(reports: &[(usize, bool)]) -> u128 {
    reports.iter().map(|&(count, _)| count as u128).sum()
}

/// Require every take at the sentinel to carry its lower-bound flag.
fn assert_reports_match_the_flag(reports: &[(usize, bool)]) {
    let is_honest = reports
        .iter()
        .all(|&(count, is_lower_bound)| is_lower_bound == (count == usize::MAX));
    assert!(
        is_honest,
        "every take at the sentinel must be a lower bound, and every exact take must not be: \
         {reports:?}"
    );
}

/// Whether a shortfall has a lower-bound report or a saturated pending count.
fn is_shortfall_flagged(reports: &[(usize, bool)], pending: u128) -> bool {
    reports.iter().any(|&(_, is_lower_bound)| is_lower_bound) || pending == usize::MAX as u128
}

/// Assert that a seeded tally neither invents nor silently hides drops.
///
/// The seeded count and the two refusals are known, so with `u128` arithmetic
/// the reports plus the still-pending count must never exceed them. A
/// shortfall is permitted only when a saturated take reported a lower bound or
/// the pending count is still saturated: that is exactly the information the
/// finite counter could not retain.
fn assert_seeded_accounting(reports: &[(usize, bool)], pending: usize, seed: usize) {
    let reported = reported_total(reports);
    let pending = pending as u128;
    let produced = seed as u128 + SEEDED_REFUSALS as u128;
    assert!(
        reported + pending <= produced,
        "reports ({reported}) plus pending ({pending}) must not fabricate more than {produced} \
         drops"
    );
    assert_reports_match_the_flag(reports);
    if reported + pending < produced {
        assert!(
            is_shortfall_flagged(reports, pending),
            "a shortfall of {} must be flagged by a lower-bound report or a saturated pending \
             count; reports {reports:?}, pending {pending}",
            produced - reported - pending
        );
    }
}

#[rstest]
#[case::high(PushPriority::High)]
#[case::low(PushPriority::Low)]
fn concurrent_drops_are_all_counted(#[case] priority: PushPriority) {
    // Threshold three, two drops: the reset cannot fire, so the counter must
    // read exactly two on every interleaving. This is the increment rule on
    // its own, observed before any reset can hide it.
    model(move || {
        let fixture = full_queue_and_dlq(priority, 3);
        let probe = fixture.handle.probe();
        drop_concurrently(&fixture.handle, priority);
        assert_eq!(
            probe.dlq_drop_count(),
            2,
            "two failed dead-letter sends must count two, whatever the interleaving"
        );
    });
}

#[rstest]
#[case::high(PushPriority::High)]
#[case::low(PushPriority::Low)]
fn the_counter_resets_at_the_logging_threshold(#[case] priority: PushPriority) {
    // Threshold two, two drops: whichever producer increments second reaches
    // the threshold, logs and resets, so the counter must end at zero.
    model(move || {
        let fixture = full_queue_and_dlq(priority, 2);
        let probe = fixture.handle.probe();
        drop_concurrently(&fixture.handle, priority);
        assert_eq!(
            probe.dlq_drop_count(),
            0,
            "reaching the logging threshold must reset the counter"
        );
    });
}

#[rstest]
#[case::high(PushPriority::High)]
#[case::low(PushPriority::Low)]
fn every_drop_is_reported_or_still_counted(#[case] priority: PushPriority) {
    // Three producers, threshold two: at least one producer reaches the
    // threshold and reports, while the others may increment around its
    // reset. Every failed dead-letter send must end up either in a report
    // or still in the counter, never in both and never in neither, so the
    // two together equal the three drops on every interleaving. A reset that
    // reports one value and clears another loses or double-counts drops.
    model(move || {
        let fixture = full_queue_and_dlq(priority, 2);
        let probe = fixture.handle.probe();
        drop_from_each(&fixture.handle, priority, &[1, 2, 3]);
        let reported = probe.dlq_reported_count();
        let remaining = probe.dlq_drop_count();
        assert_eq!(
            reported + remaining,
            3,
            "reported ({reported}) plus remaining ({remaining}) must equal the three drops"
        );
    });
}

#[test]
fn drops_into_a_dead_letter_queue_with_room_count_nothing() {
    // The narrowness half of the increment rule: only a failed dead-letter
    // send counts. Two drops land in a queue with room for both.
    model(|| {
        let fixture = full_queue(PushPriority::High, Some(2), 3);
        let probe = fixture.handle.probe();
        drop_concurrently(&fixture.handle, PushPriority::High);
        assert_eq!(
            probe.dlq_drop_count(),
            0,
            "a drop the dead-letter queue accepted is not a lost frame"
        );
    });
}

#[test]
fn drops_without_a_dead_letter_queue_count_nothing() {
    // Without a dead-letter queue there is nothing to fail to send to, so
    // nothing is counted.
    model(|| {
        let fixture = full_queue(PushPriority::High, None, 3);
        let probe = fixture.handle.probe();
        drop_concurrently(&fixture.handle, PushPriority::High);
        assert_eq!(
            probe.dlq_drop_count(),
            0,
            "the counter must stay at zero when no dead-letter queue is configured"
        );
    });
}

#[rstest]
#[case::near_the_limit_without_counted_logging(usize::MAX - 1, 0)]
#[case::near_the_limit_with_counted_logging(usize::MAX - 1, 1)]
#[case::at_the_limit_with_counted_logging(usize::MAX, 1)]
fn seeded_saturation_reports_only_what_it_can_prove(
    #[case] seed: usize,
    #[case] log_every_n: usize,
) {
    // Two producers race a saturating `fetch_update` against a `swap(0)` take.
    // Loom explores the increment/take interleavings, including a compare-and-
    // swap retry when the take clears the tally between a producer's read and
    // write. With cadence zero nothing may report and the pending count must
    // stay at the limit; with cadence one a take that observes `usize::MAX`
    // must flag a lower bound, and a refusal landing after the take begins an
    // exact new epoch. The `u128` accounting admits only the drop a saturated
    // epoch cannot distinguish: it must never invent a drop, and a shortfall
    // must be flagged rather than presented as exact.
    model(move || {
        let fixture = full_queue_and_dlq(PushPriority::High, log_every_n);
        let probe = fixture.handle.probe();
        probe.seed_pending(seed);
        drop_concurrently(&fixture.handle, PushPriority::High);

        let reports = probe.reports();
        let pending = probe.dlq_drop_count();
        if log_every_n == 0 {
            assert!(
                reports.is_empty(),
                "a zero cadence must not report within the interval: {reports:?}"
            );
        } else {
            assert!(
                !reports.is_empty(),
                "a cadence of one must report a saturated take; pending {pending}"
            );
        }
        assert_seeded_accounting(&reports, pending, seed);
    });
}
