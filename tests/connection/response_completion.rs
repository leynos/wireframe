//! Response completion and post-completion polling tests.
//!
//! Every run-loop test that closes its push lanes before the response ends
//! exits on the same iteration as completion, so it cannot distinguish a
//! cleared response from one that is polled again. These tests keep both push
//! lanes open, which forces a post-completion `next_event` cycle and makes the
//! difference observable.

use std::{
    panic::{AssertUnwindSafe, resume_unwind},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    task::Poll,
    time::Duration,
};

use futures::{FutureExt as _, stream};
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
    test_helpers::{JoinOutcome, ServerTaskGuard},
};
use wireframe_testing::{TestError, TestResult};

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

/// The actor run's terminal result and its buffered output.
type ActorOutcome = (Result<(), WireframeError<Kaboom>>, Vec<u8>);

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

/// The response stream and the post-completion evidence it exposes.
struct CompletionStream {
    /// The stream installed in the actor.
    stream: FrameStream<u8, Kaboom>,
    /// Polls observed after the first completion.
    post_completion_polls: Arc<AtomicUsize>,
    /// Set when the actor drops the stream.
    response_dropped: Arc<AtomicBool>,
}

/// One poll result from the response stream.
type StreamPoll = Poll<Option<Result<u8, WireframeError<Kaboom>>>>;

/// Mutable state owned by the response stream for its whole lifetime.
struct StreamState {
    /// How the stream completes on its first poll.
    completion: Completion,
    /// Whether the first poll has happened.
    is_first_poll: bool,
    /// Polls observed after the first completion.
    post_completion_polls: Arc<AtomicUsize>,
    /// Flag shared with the test, set when the stream is dropped.
    response_dropped: Arc<AtomicBool>,
}

impl Drop for StreamState {
    fn drop(&mut self) { self.response_dropped.store(true, Ordering::SeqCst); }
}

impl StreamState {
    /// Poll the stream, completing on the first call.
    fn poll(&mut self) -> StreamPoll {
        if std::mem::take(&mut self.is_first_poll) {
            let first_poll = match self.completion {
                Completion::Exhausted => None,
                Completion::ProtocolError => Some(Err(WireframeError::Protocol(Kaboom::Kaboom))),
            };
            return Poll::Ready(first_poll);
        }
        self.post_completion_polls.fetch_add(1, Ordering::SeqCst);
        Poll::Ready(Some(Ok(POST_COMPLETION_SENTINEL)))
    }
}

/// Build a response stream that completes on its first poll.
///
/// Every later poll counts as a post-completion poll and yields a sentinel
/// frame, so a suite that fails to stop polling the completed response is
/// detected by both the counter and the sentinel's presence in the output.
/// The stream owns the drop flag, so `clear_response` replacing the output
/// records the clearing before completion is signalled; the check runs before
/// any push, so mutant detection does not depend on select ordering.
fn completing_stream(completion: Completion) -> CompletionStream {
    let post_completion_polls = Arc::new(AtomicUsize::new(0));
    let response_dropped = Arc::new(AtomicBool::new(false));
    let mut state = StreamState {
        completion,
        is_first_poll: true,
        post_completion_polls: Arc::clone(&post_completion_polls),
        response_dropped: Arc::clone(&response_dropped),
    };
    let stream = stream::poll_fn(move |_cx| state.poll());
    CompletionStream {
        stream: Box::pin(stream),
        post_completion_polls,
        response_dropped,
    }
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

/// The actor under test and the evidence its completion exposes.
struct ActorUnderTest {
    /// The actor to spawn.
    actor: ConnectionActor<u8, Kaboom>,
    /// A handle that keeps both push lanes open.
    push_handle: PushHandle<u8>,
    /// Polls observed after the first completion.
    post_completion_polls: Arc<AtomicUsize>,
    /// Set when the actor drops the response stream.
    response_dropped: Arc<AtomicBool>,
}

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
    let CompletionStream {
        stream,
        post_completion_polls,
        response_dropped,
    } = completing_stream(completion);
    let actor = ConnectionActor::with_hooks(
        ConnectionChannels::new(push_queues, handle),
        Some(stream),
        shutdown,
        hooks,
    );
    Ok(ActorUnderTest {
        actor,
        push_handle,
        post_completion_polls,
        response_dropped,
    })
}

/// Settle the actor after the test body completes.
///
/// On success the body has already requested shutdown, so the actor join is
/// bounded by [`HOOK_WAIT`] and the actor's result is returned. A body error or
/// panic aborts and awaits the actor before propagating that outcome.
async fn settle_actor(
    guard: ServerTaskGuard<ActorOutcome>,
    body_outcome: Result<Result<(), TestError>, Box<dyn std::any::Any + Send>>,
) -> TestResult<ActorOutcome> {
    match body_outcome {
        Ok(Ok(())) => match guard.join_within(HOOK_WAIT).await {
            JoinOutcome::Finished(outcome) => Ok(outcome),
            JoinOutcome::Failed(error) => Err(format!("the actor task failed: {error}").into()),
            JoinOutcome::TimedOut => Err("the actor did not stop after cancellation".into()),
        },
        Ok(Err(error)) => {
            let _cleanup = guard.abort_and_join().await;
            Err(error)
        }
        Err(payload) => {
            let _cleanup = guard.abort_and_join().await;
            resume_unwind(payload)
        }
    }
}

/// Push a follow-up frame and wait until it is written.
///
/// The push and the write wait are both bounded; failures propagate to the
/// caller, whose guarded settlement aborts and awaits the actor.
async fn wait_for_follow_up(
    observations: &mut HookObservations,
    push_handle: &PushHandle<u8>,
) -> TestResult<()> {
    timeout(HOOK_WAIT, push_handle.push_high_priority(FOLLOW_UP_FRAME))
        .await
        .map_err(|_| "the follow-up push stalled")?
        .map_err(|error| format!("the follow-up push failed: {error}"))?;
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
    // Skipping the first slice leaves one slice per terminator, which keeps
    // this clear of Clippy's naive byte-count lint.
    let terminators = out
        .split(|frame| *frame == STREAM_END_FRAME)
        .skip(1)
        .count();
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
/// which proves the response was cleared rather than re-polled. The drop check
/// runs before the follow-up push, so it cannot be won by the biased select
/// choosing the push first. Every wait is bounded, and the actor is cancelled
/// only after the follow-up has been written.
#[rstest]
#[case::exhausted(Completion::Exhausted)]
#[case::protocol_error(Completion::ProtocolError)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn completed_response_is_not_repolled(#[case] completion: Completion) -> TestResult {
    let shutdown = CancellationToken::new();
    let (hooks, mut observations) = completion_hooks();
    let ActorUnderTest {
        mut actor,
        push_handle,
        post_completion_polls,
        response_dropped,
    } = actor_with_completing_response(completion, shutdown.clone(), hooks)?;
    let guard = ServerTaskGuard::new(tokio::spawn(async move {
        let mut out = Vec::new();
        let result = actor.run(&mut out).await;
        (result, out)
    }));

    let outcome = AssertUnwindSafe(async {
        timeout(HOOK_WAIT, observations.command_end_signal.notified())
            .await
            .map_err(|_| "on_command_end did not fire")?;

        // Clearing the response drops the stream before any push can be selected.
        assert!(
            response_dropped.load(Ordering::SeqCst),
            "the completed response must be cleared before the follow-up push"
        );

        wait_for_follow_up(&mut observations, &push_handle).await?;

        assert!(
            guard.is_running(),
            "the actor must still run after the response completes"
        );
        shutdown.cancel();
        Ok::<(), TestError>(())
    })
    .catch_unwind()
    .await;

    let (result, out) = settle_actor(guard, outcome).await?;
    result.map_err(|error| format!("actor run failed: {error:?}"))?;
    assert_completion_outcome(completion, &observations, &post_completion_polls, &out);
    Ok(())
}
