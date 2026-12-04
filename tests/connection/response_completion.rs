//! Response completion and post-completion polling tests.
//!
//! Every run-loop test that closes its push lanes before the response ends
//! exits on the same iteration as completion, so it cannot distinguish a
//! cleared response from one that is polled again. These tests keep both push
//! lanes open, which forces a post-completion `next_event` cycle and makes the
//! difference observable.

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::Poll,
    time::Duration,
};

use futures::stream;
use rstest::rstest;
use serial_test::serial;
use tokio::{
    sync::{Notify, watch},
    time::timeout,
};
use tokio_util::sync::CancellationToken;
use wireframe::{
    connection::{ConnectionActor, ConnectionChannels},
    hooks::{ConnectionContext, CustomProtocolHooks, ProtocolHooks},
    push::{PushHandle, PushQueues},
    response::{FrameStream, WireframeError},
};
use wireframe_testing::{TestResult, push_expect};

/// How the response stream completes on its first poll.
#[derive(Clone, Copy, Debug)]
enum Completion {
    /// The stream reports exhaustion, so the actor owes a terminator.
    Exhausted,
    /// The stream reports a protocol error, which emits no terminator.
    ProtocolError,
}

/// Protocol error marker carried by the failing completion.
#[derive(Debug)]
enum Kaboom {
    /// The only variant; carried so the error hook can observe it.
    Kaboom,
}

/// Frame value the actor emits for a terminated stream.
const STREAM_END_FRAME: u8 = 0xee;
/// Frame pushed after the response completes.
const FOLLOW_UP_FRAME: u8 = 0x42;
/// Frame the stream would yield if the actor polled it after completion.
const POST_COMPLETION_SENTINEL: u8 = 0xaa;
/// Every hook wait shares one bound so a stalled actor fails fast.
const HOOK_WAIT: Duration = Duration::from_millis(500);

/// Counters and signals populated by the completion hooks.
struct HookObservations {
    /// Number of `on_command_end` invocations.
    command_end_count: Arc<AtomicUsize>,
    /// Signalled by every `on_command_end` invocation.
    command_end_signal: Arc<Notify>,
    /// Number of `handle_error` invocations.
    error_count: Arc<AtomicUsize>,
    /// Last frame observed by `before_send`.
    before_send_rx: watch::Receiver<u8>,
}

/// Build a response stream that completes on its first poll.
///
/// Every later poll counts as a post-completion poll and yields a sentinel
/// frame, so a suite that fails to stop polling the completed response is
/// detected by both the counter and the sentinel's presence in the output.
fn completing_stream(completion: Completion) -> (FrameStream<u8, Kaboom>, Arc<AtomicUsize>) {
    let post_completion_polls = Arc::new(AtomicUsize::new(0));
    let polls = Arc::clone(&post_completion_polls);
    let mut is_first_poll = true;
    let stream = stream::poll_fn(move |_cx| {
        if std::mem::take(&mut is_first_poll) {
            let first_poll = match completion {
                Completion::Exhausted => None,
                Completion::ProtocolError => Some(Err(WireframeError::Protocol(Kaboom::Kaboom))),
            };
            return Poll::Ready(first_poll);
        }
        polls.fetch_add(1, Ordering::SeqCst);
        Poll::Ready(Some(Ok(POST_COMPLETION_SENTINEL)))
    });
    (Box::pin(stream), post_completion_polls)
}

/// Build the completion hooks and the observations they populate.
fn completion_hooks() -> (ProtocolHooks<u8, Kaboom>, HookObservations) {
    let command_end_count = Arc::new(AtomicUsize::new(0));
    let error_count = Arc::new(AtomicUsize::new(0));
    let command_end_signal = Arc::new(Notify::new());
    let (before_send_tx, before_send_rx) = watch::channel(0_u8);

    let command_end_hook = Arc::clone(&command_end_count);
    let command_end_notify = Arc::clone(&command_end_signal);
    let error_hook = Arc::clone(&error_count);
    let hooks = CustomProtocolHooks {
        on_command_end: Some(Box::new(move |_ctx: &mut ConnectionContext| {
            command_end_hook.fetch_add(1, Ordering::SeqCst);
            command_end_notify.notify_one();
        })),
        before_send: Some(Box::new(
            move |frame: &mut u8, _ctx: &mut ConnectionContext| {
                before_send_tx.send_replace(*frame);
            },
        )),
        handle_error: Some(Box::new(
            move |_error: Kaboom, _ctx: &mut ConnectionContext| {
                error_hook.fetch_add(1, Ordering::SeqCst);
            },
        )),
        stream_end: Some(Box::new(|_ctx: &mut ConnectionContext| {
            Some(STREAM_END_FRAME)
        })),
        ..CustomProtocolHooks::default()
    }
    .into();
    let observations = HookObservations {
        command_end_count,
        command_end_signal,
        error_count,
        before_send_rx,
    };
    (hooks, observations)
}

/// The actor under test, its retained push handle, and its poll counter.
type ActorUnderTest = (
    ConnectionActor<u8, Kaboom>,
    PushHandle<u8>,
    Arc<AtomicUsize>,
);

/// Build an actor whose response completes on its first poll.
///
/// The returned handle keeps both push lanes open, so completion cannot end
/// the actor loop on the same iteration.
fn actor_with_completing_response(
    completion: Completion,
    shutdown: CancellationToken,
    hooks: ProtocolHooks<u8, Kaboom>,
) -> TestResult<ActorUnderTest> {
    let (push_queues, handle) = PushQueues::<u8>::builder()
        .high_capacity(8)
        .low_capacity(8)
        .build()?;
    let push_handle = handle.clone();
    let (response, post_completion_polls) = completing_stream(completion);
    let actor = ConnectionActor::with_hooks(
        ConnectionChannels::new(push_queues, handle),
        Some(response),
        shutdown,
        hooks,
    );
    Ok((actor, push_handle, post_completion_polls))
}

/// Wait for completion, then prove a post-completion cycle wrote a push.
async fn wait_for_completion_and_follow_up(
    observations: &mut HookObservations,
    push_handle: &PushHandle<u8>,
) -> TestResult<()> {
    timeout(HOOK_WAIT, observations.command_end_signal.notified())
        .await
        .map_err(|_| "on_command_end did not fire")?;

    push_expect!(
        push_handle.push_high_priority(FOLLOW_UP_FRAME),
        "push follow-up"
    )?;
    timeout(
        HOOK_WAIT,
        observations
            .before_send_rx
            .wait_for(|frame| *frame == FOLLOW_UP_FRAME),
    )
    .await
    .map_err(|_| "the follow-up frame was never written")?
    .map_err(|_| "the before_send channel closed before the follow-up frame")?;
    Ok(())
}

/// Assert the completion variant's observable outcome.
fn assert_completion_outcome(
    completion: Completion,
    observations: &HookObservations,
    post_completion_polls: &AtomicUsize,
    out: &[u8],
) {
    assert_eq!(
        observations.command_end_count.load(Ordering::SeqCst),
        1,
        "on_command_end must run exactly once"
    );
    assert_eq!(
        post_completion_polls.load(Ordering::SeqCst),
        0,
        "a completed response must not be polled again"
    );
    assert!(
        !out.contains(&POST_COMPLETION_SENTINEL),
        "a completed response must not emit another frame"
    );
    assert!(
        out.contains(&FOLLOW_UP_FRAME),
        "the follow-up push must be written"
    );
    // Counting separators keeps this clear of Clippy's naive byte-count lint.
    let terminators = out.split(|frame| *frame == STREAM_END_FRAME).count() - 1;
    match completion {
        Completion::Exhausted => {
            assert_eq!(
                terminators, 1,
                "an exhausted stream emits exactly one terminator"
            );
            assert_eq!(
                observations.error_count.load(Ordering::SeqCst),
                0,
                "exhaustion is not a protocol error"
            );
        }
        Completion::ProtocolError => {
            assert_eq!(terminators, 0, "a protocol error emits no terminator");
            assert_eq!(
                observations.error_count.load(Ordering::SeqCst),
                1,
                "the error hook must run exactly once"
            );
        }
    }
}

/// A completed response must stop being polled even while pushes stay open.
///
/// Keeping both push lanes open forces a post-completion `next_event` cycle,
/// which proves the response was cleared rather than re-polled. The actor is
/// cancelled only after that cycle has written a follow-up push, so no test
/// step depends on a sleep or a wall-clock race.
#[rstest]
#[case::exhausted(Completion::Exhausted)]
#[case::protocol_error(Completion::ProtocolError)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn completed_response_is_not_repolled(#[case] completion: Completion) -> TestResult {
    let shutdown = CancellationToken::new();
    let (hooks, mut observations) = completion_hooks();
    let (mut actor, push_handle, post_completion_polls) =
        actor_with_completing_response(completion, shutdown.clone(), hooks)?;
    let join = tokio::spawn(async move {
        let mut out = Vec::new();
        let result = actor.run(&mut out).await;
        (result, out)
    });

    wait_for_completion_and_follow_up(&mut observations, &push_handle).await?;

    assert!(
        !join.is_finished(),
        "the actor must still run after the response completes"
    );
    shutdown.cancel();
    let (result, out) = join.await?;
    result.map_err(|error| format!("actor run failed: {error:?}"))?;
    assert_completion_outcome(completion, &observations, &post_completion_polls, &out);
    Ok(())
}
