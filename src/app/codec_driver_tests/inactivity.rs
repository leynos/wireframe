//! Which pipeline occurrences re-arm the connection's inactivity deadline.
//!
//! The pipeline owns the connection's context, so it is the one place that
//! tells the deadline about activity. These tests pin the rule a streaming
//! handler depends on: a reply sent before its request has finished arriving
//! is not activity, because the peer has still completed nothing.

use std::time::Duration;

use bytes::Bytes;
use rstest::rstest;
use tokio::time::{Instant, advance};

use crate::{
    app::codec_driver::FramePipeline,
    hooks::ConnectionContext,
    inactivity::{
        ActivityEvent,
        InactivityConfig,
        InactivityHandle,
        InactivityTimer,
        ReplySubject,
    },
};

/// Period the deadline is configured with.
const PERIOD: Duration = Duration::from_secs(60);

/// Virtual time into the period at which each test ends a reply.
const REPLIED_AT: Duration = Duration::from_secs(45);

/// Build a pipeline whose context carries an armed deadline, and its timer.
fn pipeline_with_deadline() -> (FramePipeline<Bytes>, InactivityTimer) {
    let handle = InactivityHandle::armed(InactivityConfig::new(PERIOD));
    let timer = handle.timer();
    let mut pipeline = FramePipeline::new(None);
    pipeline.set_context(ConnectionContext::default().with_inactivity(Some(handle)));
    (pipeline, timer)
}

/// A reply ends at [`REPLIED_AT`]; the deadline must expire `remaining` later.
///
/// `completed_first` records a completed message when the connection starts,
/// which is the case that matters most: a message that completed earlier must
/// not lend its completion to a reply that answers an unfinished request.
#[rstest]
#[case::a_reply_to_a_completed_message_restarts_the_period(
    ReplySubject::CompletedMessage,
    false,
    PERIOD
)]
#[case::an_early_reply_leaves_the_deadline_alone(
    ReplySubject::UnfinishedMessage,
    false,
    Duration::from_secs(15)
)]
#[case::an_early_reply_cannot_borrow_an_earlier_completion(
    ReplySubject::UnfinishedMessage,
    true,
    Duration::from_secs(15)
)]
#[tokio::test(start_paused = true)]
async fn a_reply_restarts_the_period_only_when_it_answers_a_completed_message(
    #[case] subject: ReplySubject,
    #[case] completed_first: bool,
    #[case] remaining: Duration,
) {
    let (mut pipeline, mut timer) = pipeline_with_deadline();
    if completed_first {
        pipeline.record_activity(ActivityEvent::MessageCompleted);
    }

    advance(REPLIED_AT).await;
    pipeline.set_reply_subject(subject);
    pipeline.on_command_end();
    let replied = Instant::now();
    timer.expired().await;

    assert_eq!(replied.elapsed(), remaining);
}
