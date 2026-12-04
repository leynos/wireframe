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
    inactivity::{ActivityEvent, InactivityConfig, InactivityHandle, InactivityTimer},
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

/// `completed` is offered before the reply ends at [`REPLIED_AT`]; the
/// deadline must then expire `remaining` later.
#[rstest]
#[case::an_early_reply_leaves_the_deadline_alone(None, Duration::from_secs(15))]
#[case::a_decoded_frame_does_not_earn_the_reply(
    Some(ActivityEvent::FrameDecoded),
    Duration::from_secs(15)
)]
#[case::the_reply_to_a_completed_message_restarts_the_period(
    Some(ActivityEvent::MessageCompleted),
    PERIOD
)]
#[tokio::test(start_paused = true)]
async fn a_reply_restarts_the_period_only_for_a_completed_message(
    #[case] before_reply: Option<ActivityEvent>,
    #[case] remaining: Duration,
) {
    let (mut pipeline, mut timer) = pipeline_with_deadline();
    if let Some(event) = before_reply {
        pipeline.record_activity(event);
    }

    advance(REPLIED_AT).await;
    pipeline.on_command_end();
    let replied = Instant::now();
    timer.expired().await;

    assert_eq!(replied.elapsed(), remaining);
}
