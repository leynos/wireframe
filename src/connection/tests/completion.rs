//! Completion-hook ordering tests for the connection actor.
//!
//! A streamed or multi-packet response announces completion while its
//! terminator frame is still buffered. These tests pin the ordering the
//! prepared server path relies on: the protocol completion hook runs only
//! after the terminator has been written successfully.

use std::{
    future::Future,
    io,
    sync::{
        Arc,
        Mutex,
        PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
};

use rstest::rstest;
use tokio::{sync::mpsc, time::timeout};
use tokio_util::sync::CancellationToken;

use super::{ActorState, Event, test_actor, test_actor_with_shutdown};
use crate::{
    app::Envelope,
    connection::{FrameSink, PushSink, ResponseOutcome},
    hooks::{CustomProtocolHooks, ProtocolHooks},
    response::{FrameStream, Response},
};

/// Sink that records each successful write in a shared event log.
struct RecordingSink {
    events: Arc<Mutex<Vec<&'static str>>>,
}

impl FrameSink<Envelope> for RecordingSink {
    // Recording cannot block, so the future is returned ready rather than
    // declared `async`; a needless `async` is rejected by the project lints.
    fn send_frame(&mut self, _frame: Envelope) -> impl Future<Output = io::Result<()>> + Send {
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push("write");
        std::future::ready(Ok(()))
    }
}

impl PushSink<Envelope> for RecordingSink {
    fn send_push(&mut self, _frame: Envelope) -> impl Future<Output = io::Result<()>> + Send {
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push("write");
        std::future::ready(Ok(()))
    }
}

/// Sink that rejects every write, modelling a lost peer.
struct FailingSink;

impl FrameSink<Envelope> for FailingSink {
    // The failure is immediate, so no `async` state machine is needed.
    fn send_frame(&mut self, _frame: Envelope) -> impl Future<Output = io::Result<()>> + Send {
        std::future::ready(Err(io::Error::other("peer lost")))
    }
}

impl PushSink<Envelope> for FailingSink {
    fn send_push(&mut self, _frame: Envelope) -> impl Future<Output = io::Result<()>> + Send {
        std::future::ready(Err(io::Error::other("peer lost")))
    }
}

/// Hooks recording the completion hook alongside a supplied terminator.
fn ordering_hooks(events: Arc<Mutex<Vec<&'static str>>>) -> ProtocolHooks<Envelope, ()> {
    CustomProtocolHooks {
        on_command_end: Some(Box::new(move |_ctx| {
            events
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push("hook");
        })),
        stream_end: Some(Box::new(|_ctx| Some(Envelope::new(9, None, vec![])))),
        ..CustomProtocolHooks::default()
    }
    .into()
}

fn recorded_events(events: &Arc<Mutex<Vec<&'static str>>>) -> Vec<&'static str> {
    events
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Build a response that yields one frame and then drains.
async fn draining_response(is_streaming: bool) -> io::Result<Response<Envelope, ()>> {
    if is_streaming {
        let stream: FrameStream<Envelope, ()> = Box::pin(futures::stream::iter(vec![Ok(
            Envelope::new(1, None, vec![1]),
        )]));
        return Ok(Response::Stream(stream));
    }
    let (sender, receiver) = mpsc::channel(4);
    sender
        .send(Envelope::new(1, None, vec![1]))
        .await
        .map_err(|error| io::Error::other(format!("channel should accept a frame: {error}")))?;
    drop(sender);
    Ok(Response::MultiPacket(receiver))
}

/// Streams and drained channels both finish writing before the hook runs.
#[rstest]
#[case::stream(true)]
#[case::multi_packet(false)]
#[tokio::test]
async fn completion_hook_runs_after_the_terminator_is_written(#[case] is_streaming: bool) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let mut actor = test_actor(ordering_hooks(Arc::clone(&events))).expect("actor should build");
    let mut sink = RecordingSink {
        events: Arc::clone(&events),
    };

    actor
        .install_response(
            draining_response(is_streaming)
                .await
                .expect("channel should accept a frame"),
            None,
            &mut sink,
        )
        .await
        .expect("response should drive to completion");

    assert_eq!(
        recorded_events(&events),
        vec!["write", "write", "hook"],
        "the completion hook must run only after the terminator write"
    );
}

/// A cancelled response must not leave its completion hook pending.
///
/// A streamed reply schedules its hook before the terminator is written. When
/// the write is abandoned, the pending flag must be cleared with the output;
/// otherwise a later successful write on the same connection would run the
/// cancelled response's `on_command_end` in its place.
#[tokio::test(start_paused = true)]
async fn a_cancelled_response_does_not_run_its_hook_on_a_later_write() {
    let calls = Arc::new(AtomicUsize::new(0));
    let hook_calls = Arc::clone(&calls);
    let hooks = CustomProtocolHooks {
        on_command_end: Some(Box::new(move |_ctx| {
            hook_calls.fetch_add(1, Ordering::SeqCst);
        })),
        stream_end: Some(Box::new(|_ctx| Some(Envelope::new(9, None, vec![])))),
        ..CustomProtocolHooks::default()
    };
    let shutdown = CancellationToken::new();
    let mut actor =
        test_actor_with_shutdown(shutdown.clone(), hooks.into()).expect("actor should build");
    let stream: FrameStream<Envelope, ()> = Box::pin(futures::stream::iter(vec![Ok(
        Envelope::new(1, None, vec![1]),
    )]));
    actor
        .set_response(Some(stream))
        .expect("a stream can be installed");

    // Schedule the hook exactly as a terminator write does, then cancel the
    // connection so the buffered frame's write is abandoned.
    actor.defer_command_end();
    shutdown.cancel();
    let mut state = ActorState::new(true, false);
    let cancelled = timeout(
        std::time::Duration::from_secs(5),
        actor.dispatch_and_write(
            Event::Response(Some(Ok(Envelope::new(2, None, vec![2])))),
            &mut state,
            &mut GatedSink,
        ),
    )
    .await
    .expect("the cancellation must not hang")
    .expect("cancellation is not a transport error");
    assert_eq!(
        cancelled,
        Some(ResponseOutcome::Cancelled),
        "the buffered write must be abandoned"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "the cancellation branch must not run the deferred hook"
    );

    // A later successful write reaches run_deferred_command_end. If the flag
    // survived the cancellation, it would run the cancelled response's hook.
    let mut later_state = ActorState::new(false, false);
    actor
        .dispatch_and_write(Event::Idle, &mut later_state, &mut ReadySink)
        .await
        .expect("an idle event is not a transport error");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "a later write must not run the cancelled response's completion hook"
    );
}

/// Sink whose writes never resolve, so cancellation abandons them.
struct GatedSink;

impl FrameSink<Envelope> for GatedSink {
    fn send_frame(&mut self, _frame: Envelope) -> impl Future<Output = io::Result<()>> + Send {
        std::future::pending()
    }
}

impl PushSink<Envelope> for GatedSink {
    fn send_push(&mut self, _frame: Envelope) -> impl Future<Output = io::Result<()>> + Send {
        std::future::pending()
    }
}

/// Sink that accepts every write immediately.
struct ReadySink;

impl FrameSink<Envelope> for ReadySink {
    fn send_frame(&mut self, _frame: Envelope) -> impl Future<Output = io::Result<()>> + Send {
        std::future::ready(Ok(()))
    }
}

impl PushSink<Envelope> for ReadySink {
    fn send_push(&mut self, _frame: Envelope) -> impl Future<Output = io::Result<()>> + Send {
        std::future::ready(Ok(()))
    }
}

#[tokio::test]
async fn completion_hook_is_skipped_when_the_terminator_write_fails() {
    let events = Arc::new(Mutex::new(Vec::new()));
    let mut actor = test_actor(ordering_hooks(Arc::clone(&events))).expect("actor should build");
    let stream: FrameStream<Envelope, ()> = Box::pin(futures::stream::empty());
    let mut sink = FailingSink;

    actor
        .install_response(Response::Stream(stream), None, &mut sink)
        .await
        .expect_err("a failed terminator write must be reported");

    assert!(
        recorded_events(&events).is_empty(),
        "a failed write must not report command completion"
    );
}
