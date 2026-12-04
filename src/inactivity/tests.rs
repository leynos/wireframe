//! Unit and property tests for the inactivity deadline.
//!
//! Every timed test runs on a paused Tokio clock, which is the injected clock
//! the deadline is specified against: the assertions measure virtual time, so
//! they are exact rather than tolerant of scheduling.

use std::time::Duration;

use proptest::prelude::*;
use rstest::rstest;
use tokio::time::{Instant, advance, timeout};

use super::{
    ActivityEvent,
    ActivityRule,
    InactivityConfig,
    InactivityHandle,
    InactivityTimer,
    ReplyLedger,
};

/// Period used by the timed tests.
const PERIOD: Duration = Duration::from_secs(60);

/// The last instant, in whole milliseconds, before [`PERIOD`] has passed.
const JUST_BEFORE_PERIOD: Duration = Duration::from_millis(59_999);

/// Build a handle and the timer a connection loop would wait on.
fn armed(rule: ActivityRule) -> (InactivityHandle, InactivityTimer) {
    let handle = InactivityHandle::armed(InactivityConfig::new(PERIOD).rearm_on(rule));
    let timer = handle.timer();
    (handle, timer)
}

/// Wait for the timer and report the virtual time the wait took.
async fn time_to_expiry(timer: &mut InactivityTimer) -> Duration {
    let started = Instant::now();
    timer.expired().await;
    started.elapsed()
}

#[rstest]
#[case::completed_ignores_frames(
    ActivityRule::CompletedMessage,
    ActivityEvent::FrameDecoded,
    false
)]
#[case::completed_counts_messages(
    ActivityRule::CompletedMessage,
    ActivityEvent::MessageCompleted,
    true
)]
#[case::completed_counts_replies(ActivityRule::CompletedMessage, ActivityEvent::CommandEnded, true)]
#[case::frame_counts_frames(ActivityRule::InboundFrame, ActivityEvent::FrameDecoded, true)]
#[case::frame_counts_messages(ActivityRule::InboundFrame, ActivityEvent::MessageCompleted, true)]
#[case::frame_counts_replies(ActivityRule::InboundFrame, ActivityEvent::CommandEnded, true)]
#[case::manual_ignores_frames(ActivityRule::Manual, ActivityEvent::FrameDecoded, false)]
#[case::manual_ignores_messages(ActivityRule::Manual, ActivityEvent::MessageCompleted, false)]
#[case::manual_ignores_replies(ActivityRule::Manual, ActivityEvent::CommandEnded, false)]
fn a_rule_counts_only_its_own_activity(
    #[case] rule: ActivityRule,
    #[case] event: ActivityEvent,
    #[case] counts: bool,
) {
    assert_eq!(rule.counts(event), counts);
}

#[rstest]
#[case::zero(Duration::ZERO, Duration::from_millis(1))]
#[case::sub_millisecond(Duration::from_micros(10), Duration::from_millis(1))]
#[case::minimum(Duration::from_millis(1), Duration::from_millis(1))]
#[case::ordinary(Duration::from_secs(90), Duration::from_secs(90))]
fn a_period_is_raised_to_the_minimum(#[case] requested: Duration, #[case] effective: Duration) {
    assert_eq!(InactivityConfig::new(requested).period(), effective);
}

#[tokio::test(start_paused = true)]
async fn an_untouched_deadline_expires_after_exactly_one_period() {
    let (_handle, mut timer) = armed(ActivityRule::Manual);

    assert_eq!(time_to_expiry(&mut timer).await, PERIOD);
}

#[tokio::test(start_paused = true)]
async fn a_deadline_is_not_expired_before_its_period() {
    let (_handle, timer) = armed(ActivityRule::Manual);

    advance(JUST_BEFORE_PERIOD).await;

    assert_eq!(timer.expired_for(Instant::now()), None);
}

#[tokio::test(start_paused = true)]
async fn an_overdue_deadline_reports_the_whole_idle_time() {
    let (_handle, timer) = armed(ActivityRule::Manual);
    let overdue = Duration::from_secs(5);

    advance(PERIOD + overdue).await;

    assert_eq!(timer.expired_for(Instant::now()), Some(PERIOD + overdue));
}

#[tokio::test(start_paused = true)]
async fn a_touch_restarts_the_period() {
    let (handle, mut timer) = armed(ActivityRule::Manual);
    let before_touch = Duration::from_secs(45);

    advance(before_touch).await;
    handle.touch();

    assert_eq!(time_to_expiry(&mut timer).await, PERIOD);
}

/// A touch from another task lands while the loop is already waiting.
///
/// An armed deadline moves; a disarmed one, which has no timer to move, is
/// armed and wakes the wait.
#[rstest]
#[case::armed(false, Duration::from_secs(45))]
#[case::disarmed(true, Duration::from_secs(180))]
#[tokio::test(start_paused = true)]
async fn a_touch_during_the_wait_restarts_the_period(
    #[case] starts_disarmed: bool,
    #[case] before_touch: Duration,
) {
    let (handle, mut timer) = armed(ActivityRule::Manual);
    if starts_disarmed {
        handle.disarm();
    }
    let toucher = tokio::spawn(async move {
        tokio::time::sleep(before_touch).await;
        handle.touch();
    });

    assert_eq!(time_to_expiry(&mut timer).await, before_touch + PERIOD);
    toucher.await.expect("the touching task runs to completion");
}

#[tokio::test(start_paused = true)]
async fn a_disarmed_deadline_never_expires() {
    let (handle, mut timer) = armed(ActivityRule::Manual);

    handle.disarm();

    assert!(
        timeout(PERIOD * 10, timer.expired()).await.is_err(),
        "a disarmed deadline must stay silent"
    );
    assert_eq!(timer.expired_for(Instant::now()), None);
}

#[rstest]
#[case::counted(
    ActivityRule::CompletedMessage,
    ActivityEvent::MessageCompleted,
    PERIOD
)]
#[case::ignored(
    ActivityRule::CompletedMessage,
    ActivityEvent::FrameDecoded,
    Duration::from_secs(15)
)]
#[tokio::test(start_paused = true)]
async fn recorded_activity_restarts_the_period_only_when_the_rule_counts_it(
    #[case] rule: ActivityRule,
    #[case] event: ActivityEvent,
    #[case] remaining: Duration,
) {
    let (handle, mut timer) = armed(rule);

    advance(Duration::from_secs(45)).await;
    handle.record(event);

    assert_eq!(time_to_expiry(&mut timer).await, remaining);
}

#[tokio::test(start_paused = true)]
async fn recorded_activity_arms_a_disarmed_deadline() {
    let (handle, mut timer) = armed(ActivityRule::CompletedMessage);
    handle.disarm();

    handle.record(ActivityEvent::MessageCompleted);

    assert_eq!(time_to_expiry(&mut timer).await, PERIOD);
}

#[tokio::test(start_paused = true)]
async fn a_period_the_clock_cannot_represent_leaves_the_deadline_disarmed() {
    let handle = InactivityHandle::armed(InactivityConfig::new(Duration::MAX));

    assert!(!handle.is_armed());
}

#[tokio::test(start_paused = true)]
async fn a_deadline_has_passed_only_from_its_own_instant_onwards() {
    let (_handle, timer) = armed(ActivityRule::Manual);
    let armed_at = Instant::now();

    assert!(!timer.passed_by(armed_at + JUST_BEFORE_PERIOD));
    assert!(timer.passed_by(armed_at + PERIOD));
}

#[tokio::test(start_paused = true)]
async fn a_disarmed_deadline_has_never_passed() {
    let (handle, timer) = armed(ActivityRule::Manual);
    handle.disarm();

    assert!(!timer.passed_by(Instant::now() + PERIOD * 10));
}

/// Offer `events` to a fresh ledger and report which of them it admitted.
fn admitted(events: &[ActivityEvent]) -> Vec<bool> {
    let mut ledger = ReplyLedger::default();
    events
        .iter()
        .map(|event| {
            let admits = ledger.admits(*event);
            ledger.settle(*event);
            admits
        })
        .collect()
}

#[rstest]
#[case::a_reply_with_no_completed_message_is_not_activity(
    &[ActivityEvent::CommandEnded],
    &[false]
)]
#[case::the_reply_to_a_completed_message_is_activity(
    &[ActivityEvent::MessageCompleted, ActivityEvent::CommandEnded],
    &[true, true]
)]
#[case::a_completed_message_admits_only_one_reply(
    &[
        ActivityEvent::MessageCompleted,
        ActivityEvent::CommandEnded,
        ActivityEvent::CommandEnded,
    ],
    &[true, true, false]
)]
#[case::a_decoded_frame_does_not_earn_a_reply(
    &[ActivityEvent::FrameDecoded, ActivityEvent::CommandEnded],
    &[true, false]
)]
#[case::an_early_reply_does_not_spend_a_later_completion(
    &[
        ActivityEvent::CommandEnded,
        ActivityEvent::MessageCompleted,
        ActivityEvent::CommandEnded,
    ],
    &[false, true, true]
)]
fn the_ledger_admits_a_reply_only_for_a_completed_message(
    #[case] events: &[ActivityEvent],
    #[case] expected: &[bool],
) {
    assert_eq!(admitted(events), expected);
}

/// Generate one occurrence a connection can offer its deadline.
fn activity_event() -> impl Strategy<Value = ActivityEvent> {
    prop_oneof![
        Just(ActivityEvent::FrameDecoded),
        Just(ActivityEvent::MessageCompleted),
        Just(ActivityEvent::CommandEnded),
    ]
}

/// Count the events of one kind that the ledger admitted.
fn admitted_count(events: &[ActivityEvent], admitted: &[bool], kind: ActivityEvent) -> usize {
    events
        .iter()
        .zip(admitted)
        .filter(|(event, admits)| **event == kind && **admits)
        .count()
}

proptest! {
    /// Replies can never be admitted more often than messages were completed
    /// before them, however the two are interleaved, and inbound events are
    /// always admitted.
    #[test]
    fn admitted_replies_never_outnumber_completed_messages(
        events in proptest::collection::vec(activity_event(), 0..64),
    ) {
        let admitted = admitted(&events);

        for end in 0..=events.len() {
            let seen = events.get(..end).unwrap_or_default();
            let decided = admitted.get(..end).unwrap_or_default();
            let replies = admitted_count(seen, decided, ActivityEvent::CommandEnded);
            let completed = admitted_count(seen, decided, ActivityEvent::MessageCompleted);
            prop_assert!(replies <= completed);
        }
        let inbound_refused = events
            .iter()
            .zip(&admitted)
            .any(|(event, admits)| *event != ActivityEvent::CommandEnded && !admits);
        prop_assert!(!inbound_refused);
    }
}

/// Touch a deadline after each gap and return when it then expired.
///
/// The result is measured from the last touch, on a paused clock.
async fn expiry_after_touches(gaps_ms: &[u64]) -> Duration {
    let (handle, mut timer) = armed(ActivityRule::Manual);
    for gap in gaps_ms {
        advance(Duration::from_millis(*gap)).await;
        handle.touch();
    }
    time_to_expiry(&mut timer).await
}

proptest! {
    /// However activity is spaced, the deadline expires exactly one period
    /// after the last of it — never earlier, and never late.
    #[test]
    fn the_deadline_expires_one_period_after_the_last_touch(
        gaps_ms in proptest::collection::vec(0_u64..59_999, 0..16),
    ) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .expect("a paused current-thread runtime builds");

        let waited = runtime.block_on(expiry_after_touches(&gaps_ms));

        prop_assert_eq!(waited, PERIOD);
    }
}
